//! Phase 4: backup and restore.
//!
//! Disks are copied through libvirt (`vol-download` / `vol-upload`), so no
//! sudo is needed. A backup folder holds `domain.xml`, one file per disk,
//! the base images the disks are built on, and `manifest.toml` with a
//! sha256 for every file. Restore checks every sha256 before it changes
//! anything, then defines the VM under a new name.

use crate::control;
use crate::preset::word;
use crate::sys;
use crate::virsh::{Src, Virsh, parse_disk_sources};
use crate::vm::{gib, validate_name};
use crate::xmledit;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

const MANIFEST: &str = "manifest.toml";
const DOMAIN_XML: &str = "domain.xml";
const FORMAT_VERSION: u32 = 1;

#[derive(Serialize, Deserialize)]
pub struct Manifest {
    pub format: u32,
    pub vm: String,
    pub created: String,
    pub domain_xml: Stored,
    pub disks: Vec<Layer>,
    #[serde(default)]
    pub bases: Vec<Layer>,
}

/// A file in the backup folder.
#[derive(Serialize, Deserialize, Clone, Default)]
pub struct Stored {
    pub file: String,
    pub sha256: String,
    pub size: u64,
}

/// One disk image: a VM disk (`target` set) or a base image under it.
#[derive(Serialize, Deserialize, Clone)]
pub struct Layer {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// Path on the host when the backup was made.
    pub path: String,
    pub pool: String,
    pub vol: String,
    pub format: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backing: Option<String>,
    pub compressed: bool,
    pub stored: Stored,
    #[serde(skip)]
    pub used: u64,
}

type Res<T> = Result<T, (i32, String)>;

fn fail(e: String) -> (i32, String) {
    (1, e)
}

fn report(r: Res<()>) -> i32 {
    match r {
        Ok(()) => 0,
        Err((c, e)) => {
            if e == "Cancelled" {
                println!("Cancelled");
            } else {
                eprintln!("error: {e}");
            }
            c
        }
    }
}

/// Backup root: `--dir` or `~/vmyard-backups`. Made private only when
/// vmyard creates it (an existing folder keeps its permissions).
fn backup_root(dir: Option<&Path>) -> Result<PathBuf, String> {
    let d = match dir {
        Some(d) => std::path::absolute(d).map_err(|e| format!("{}: {e}", d.display()))?,
        None => sys::home()?.join("vmyard-backups"),
    };
    sys::path_str(&d)?;
    if !d.exists() {
        sys::make_private_dir(&d)?;
    } else if !d.is_dir() {
        return Err(format!("{} is not a folder", d.display()));
    }
    Ok(d)
}

fn ext(format: &str) -> &'static str {
    if format == "qcow2" { "qcow2" } else { "raw" }
}

/// File name inside a backup folder: one plain name, no path.
fn safe_file(f: &str) -> Result<(), String> {
    let ok = !f.is_empty()
        && f.len() <= 128
        && !f.starts_with('.')
        && f.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if ok {
        Ok(())
    } else {
        Err(format!("manifest: bad file name {f:?}"))
    }
}

/// Disks of the VM and every base image under them.
fn plan_layers(v: &Virsh, xml: &str) -> Result<(Vec<Layer>, Vec<Layer>), String> {
    let mut disks = Vec::new();
    let mut bases: Vec<Layer> = Vec::new();
    for d in parse_disk_sources(xml)? {
        if d.device != "disk" {
            continue;
        }
        word("disk target", &d.target)?;
        let path = match &d.src {
            Src::File(p) => p.clone(),
            Src::Volume { pool, vol } => v.vol_path(pool, vol)?,
            Src::Empty => {
                println!("  note: disk {} has no source, skipped", d.target);
                continue;
            }
            Src::Other(k) => {
                return Err(format!(
                    "disk {}: type {k:?} is not supported (only file and pool disks)",
                    d.target
                ));
            }
        };
        let mut l = layer(v, &path)?;
        l.target = Some(d.target.clone());
        let mut next = l.backing.clone();
        disks.push(l);
        let mut depth = 0;
        while let Some(bp) = next {
            depth += 1;
            if depth > 16 {
                return Err(format!("backing chain of {path} is too deep"));
            }
            if bases.iter().any(|b| b.path == bp) {
                break;
            }
            let b = layer(v, &bp)?;
            next = b.backing.clone();
            bases.push(b);
        }
    }
    if disks.is_empty() {
        return Err("VM has no disks to back up".into());
    }
    Ok((disks, bases))
}

fn layer(v: &Virsh, path: &str) -> Result<Layer, String> {
    let pool = v.vol_pool(path).map_err(|_| {
        format!(
            "{path} is not in a libvirt storage pool. vmyard copies disks through \
             libvirt (no sudo): add its folder as a pool first"
        )
    })?;
    let x = v.vol_xml(path)?;
    Ok(Layer {
        target: None,
        path: path.to_string(),
        pool,
        vol: x.name,
        format: x.format,
        backing: x.backing,
        compressed: false,
        stored: Stored::default(),
        used: x.allocation,
    })
}

fn stored(folder: &Path, file: &str) -> Result<Stored, String> {
    let p = folder.join(file);
    let size = std::fs::metadata(&p)
        .map_err(|e| format!("{}: {e}", p.display()))?
        .len();
    Ok(Stored {
        file: file.to_string(),
        sha256: sys::sha256_file(&p)?,
        size,
    })
}

fn set_private(p: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o600))
        .map_err(|e| format!("chmod {}: {e}", p.display()))
}

/// Copy one volume into the backup folder (and zstd it if asked).
fn download(v: &Virsh, folder: &Path, l: &mut Layer, name: &str, zstd: bool) -> Result<(), String> {
    let out = folder.join(name);
    let out_s = sys::path_str(&out)?;
    println!("  {} -> {name} ({} used)", l.path, gib(l.used));
    v.act_long(&[
        "vol-download",
        "--vol",
        &l.path,
        "--file",
        out_s,
        "--sparse",
    ])?;
    set_private(&out)?;
    let file = if zstd {
        sys::run_long("zstd", &["--rm", "-T0", "--", out_s])?;
        let z = format!("{name}.zst");
        set_private(&folder.join(&z))?;
        z
    } else {
        name.to_string()
    };
    l.compressed = zstd;
    l.stored = stored(folder, &file)?;
    Ok(())
}

pub fn create(v: &Virsh, vm: &str, dir: Option<&Path>, zstd: bool, yes: bool) -> i32 {
    report(create_inner(v, vm, dir, zstd, yes).map(|_| ()))
}

/// Make a backup. Returns the new backup folder.
pub fn create_inner(
    v: &Virsh,
    vm: &str,
    dir: Option<&Path>,
    zstd: bool,
    yes: bool,
) -> Res<PathBuf> {
    validate_name(vm).map_err(|e| (2, e))?;
    if !v.exists(vm) {
        return Err((1, format!("no VM named {vm:?}")));
    }
    if zstd && sys::find_in_path("zstd").is_none() {
        return Err((1, "zstd not found: install the zstd package".into()));
    }
    let root = backup_root(dir).map_err(|e| (2, e))?;
    let xml = v.dumpxml(vm).map_err(fail)?;
    let (mut disks, mut bases) = plan_layers(v, &xml).map_err(fail)?;
    println!("Backup of {vm}:");
    for l in disks.iter().chain(&bases) {
        let what = l.target.as_deref().unwrap_or("base");
        println!("  {what:<5} {} ({})", l.path, l.format);
    }
    if v.is_dry_run() {
        println!("[dry-run] would write {}/{vm}-<time>/", root.display());
        return Ok(root);
    }

    let state = v.state(vm).map_err(fail)?;
    let was_on = state != "shut off";
    if was_on {
        if !sys::confirm(
            &format!("{vm} is {state}. Shut it down for the backup and start it again after?"),
            yes,
        ) {
            return Err((1, "Cancelled".into()));
        }
        if state == "paused" {
            v.act(&["resume", "--domain", vm]).map_err(fail)?;
        }
        if control::stop(v, vm, 180) != 0 {
            return Err((1, format!("{vm} did not shut down; no backup made")));
        }
    }
    let r = write_backup(v, vm, &root, &xml, &mut disks, &mut bases, zstd);
    if was_on {
        println!("Starting {vm} again ...");
        if let Err(e) = v.act(&["start", "--domain", vm]) {
            eprintln!("warning: could not start {vm}: {e}");
        }
    }
    r.map_err(fail)
}

fn write_backup(
    v: &Virsh,
    vm: &str,
    root: &Path,
    xml: &str,
    disks: &mut [Layer],
    bases: &mut [Layer],
    zstd: bool,
) -> Result<PathBuf, String> {
    let (stamp, iso) = sys::utc_now();
    let folder = root.join(format!("{vm}-{stamp}"));
    if folder.exists() {
        return Err(format!("{} already exists", folder.display()));
    }
    sys::make_private_dir(&folder)?;
    let res = (|| -> Result<Manifest, String> {
        sys::write_private_file(&folder.join(DOMAIN_XML), xml.as_bytes())?;
        let domain_xml = stored(&folder, DOMAIN_XML)?;
        for l in disks.iter_mut() {
            let name = format!(
                "disk-{}.{}",
                l.target.as_deref().unwrap_or("x"),
                ext(&l.format)
            );
            download(v, &folder, l, &name, zstd)?;
        }
        for (i, l) in bases.iter_mut().enumerate() {
            let name = format!("base-{}.{}", i + 1, ext(&l.format));
            download(v, &folder, l, &name, zstd)?;
        }
        let m = Manifest {
            format: FORMAT_VERSION,
            vm: vm.to_string(),
            created: iso,
            domain_xml,
            disks: disks.to_vec(),
            bases: bases.to_vec(),
        };
        let text = toml::to_string(&m).map_err(|e| format!("manifest: {e}"))?;
        sys::write_private_file(&folder.join(MANIFEST), text.as_bytes())?;
        Ok(m)
    })();
    match res {
        Ok(m) => {
            let total: u64 = m.disks.iter().chain(&m.bases).map(|l| l.stored.size).sum();
            println!("Backup ready: {} ({})", folder.display(), gib(total));
            Ok(folder)
        }
        Err(e) => {
            let _ = std::fs::remove_dir_all(&folder);
            Err(e)
        }
    }
}

/// Read and check a manifest (names only; checksums in `verify_files`).
pub fn load(folder: &Path) -> Result<Manifest, String> {
    let p = folder.join(MANIFEST);
    let text = std::fs::read_to_string(&p).map_err(|e| format!("{}: {e}", p.display()))?;
    let m: Manifest = toml::from_str(&text).map_err(|e| format!("{}: {e}", p.display()))?;
    if m.format != FORMAT_VERSION {
        return Err(format!("manifest format {} is not supported", m.format));
    }
    validate_name(&m.vm)?;
    safe_file(&m.domain_xml.file)?;
    if m.disks.is_empty() {
        return Err("manifest has no disks".into());
    }
    for l in m.disks.iter().chain(&m.bases) {
        safe_file(&l.stored.file)?;
        if l.format != "qcow2" && l.format != "raw" {
            return Err(format!("manifest: format {:?} not supported", l.format));
        }
        if !l.path.starts_with('/') {
            return Err(format!("manifest: path {:?} is not absolute", l.path));
        }
    }
    for l in &m.disks {
        word("disk target", l.target.as_deref().unwrap_or(""))?;
    }
    for l in &m.bases {
        word("pool", &l.pool)?;
    }
    Ok(m)
}

/// Check size and sha256 of every file in the backup.
fn verify_files(folder: &Path, m: &Manifest) -> Result<(), String> {
    let all =
        std::iter::once(&m.domain_xml).chain(m.disks.iter().chain(&m.bases).map(|l| &l.stored));
    for s in all {
        let p = folder.join(&s.file);
        let meta = std::fs::metadata(&p).map_err(|e| format!("{}: {e}", p.display()))?;
        if meta.len() != s.size {
            return Err(format!("{}: size changed", s.file));
        }
        if sys::sha256_file(&p)? != s.sha256 {
            return Err(format!("{}: sha256 does not match (damaged?)", s.file));
        }
        println!("  OK  {}", s.file);
    }
    Ok(())
}

pub fn verify(folder: &Path) -> i32 {
    let r = load(folder).and_then(|m| verify_files(folder, &m));
    match r {
        Ok(()) => {
            println!("Backup OK: {}", folder.display());
            0
        }
        Err(e) => {
            eprintln!("error: {e}");
            1
        }
    }
}

pub fn list(dir: Option<&Path>) -> i32 {
    let root = match backup_root(dir) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("error: {e}");
            return 2;
        }
    };
    let mut rows = Vec::new();
    let entries = match std::fs::read_dir(&root) {
        Ok(e) => e,
        Err(e) => {
            eprintln!("error: {}: {e}", root.display());
            return 1;
        }
    };
    for e in entries.flatten() {
        let p = e.path();
        if !p.join(MANIFEST).is_file() {
            continue;
        }
        let name = e.file_name().to_string_lossy().into_owned();
        match load(&p) {
            Ok(m) => {
                let size: u64 = m.disks.iter().chain(&m.bases).map(|l| l.stored.size).sum();
                let z = if m.disks.iter().any(|l| l.compressed) {
                    "zstd"
                } else {
                    "-"
                };
                rows.push((name, m.vm, m.created, gib(size), m.disks.len(), z));
            }
            Err(err) => rows.push((
                name,
                format!("(bad: {err})"),
                String::new(),
                String::new(),
                0,
                "",
            )),
        }
    }
    if rows.is_empty() {
        println!("No backups in {}", root.display());
        return 0;
    }
    rows.sort();
    let w = rows.iter().map(|r| r.0.len()).max().unwrap_or(6).max(6);
    println!("Backups in {}:", root.display());
    println!(
        "{:<w$}  {:<16}  {:<20}  {:>9}  DISKS  ZIP",
        "FOLDER", "VM", "CREATED (UTC)", "SIZE"
    );
    for (n, vm, c, s, d, z) in rows {
        println!("{n:<w$}  {vm:<16}  {c:<20}  {s:>9}  {d:>5}  {z}");
    }
    0
}

/// Put one stored image into a pool volume.
fn upload(
    v: &Virsh,
    folder: &Path,
    l: &Layer,
    pool: &str,
    vol: &str,
    tmp: &Path,
) -> Result<(), String> {
    let src = folder.join(&l.stored.file);
    let file = if l.compressed {
        let out = tmp.join(vol);
        println!("  unpacking {} ...", l.stored.file);
        sys::run_long(
            "zstd",
            &[
                "-d",
                "-q",
                "-f",
                "-o",
                sys::path_str(&out)?,
                "--",
                sys::path_str(&src)?,
            ],
        )?;
        out
    } else {
        src
    };
    let size = std::fs::metadata(&file)
        .map_err(|e| format!("{}: {e}", file.display()))?
        .len()
        .to_string();
    println!("  {} -> pool {pool} / {vol}", l.stored.file);
    v.act(&[
        "vol-create-as",
        "--pool",
        pool,
        "--name",
        vol,
        "--capacity",
        &size,
        "--format",
        "raw",
    ])?;
    let up = v.act_long(&[
        "vol-upload",
        "--pool",
        pool,
        "--vol",
        vol,
        "--file",
        sys::path_str(&file)?,
        "--sparse",
    ]);
    if l.compressed {
        let _ = std::fs::remove_file(&file);
    }
    if let Err(e) = up {
        let _ = v.act(&["vol-delete", "--pool", pool, "--vol", vol]);
        return Err(e);
    }
    v.act(&["pool-refresh", "--pool", pool]).map(|_| ())
}

pub fn restore(v: &Virsh, folder: &Path, new: &str, pool: &str, start: bool, new_mac: bool) -> i32 {
    report(restore_inner(v, folder, new, pool, start, new_mac))
}

/// MACs used by any VM on this connection.
fn used_macs(v: &Virsh) -> Result<Vec<String>, String> {
    let mut all = Vec::new();
    for n in v.list_names()? {
        all.extend(xmledit::macs(&v.dumpxml(&n)?)?);
    }
    Ok(all)
}

fn restore_inner(
    v: &Virsh,
    folder: &Path,
    new: &str,
    pool: &str,
    start: bool,
    new_mac: bool,
) -> Res<()> {
    validate_name(new).map_err(|e| (2, e))?;
    word("pool", pool).map_err(|e| (2, e))?;
    if v.exists(new) {
        return Err((1, format!("a VM named {new:?} already exists")));
    }
    let m = load(folder).map_err(|e| (2, e))?;
    println!("Checking {} ...", folder.display());
    verify_files(folder, &m).map_err(fail)?;
    v.pool_dir(pool).map_err(fail)?;

    // Keep the old MACs if free: guests often tie their network config to
    // the MAC, so a new MAC can leave the restored VM without network.
    let xml_path = folder.join(&m.domain_xml.file);
    let xml = std::fs::read_to_string(&xml_path)
        .map_err(|e| fail(format!("{}: {e}", xml_path.display())))?;
    let wanted = xmledit::macs(&xml).map_err(fail)?;
    let taken = used_macs(v).map_err(fail)?;
    let clash = wanted.iter().any(|m| taken.contains(m));
    let drop_mac = new_mac || clash;
    if clash && !new_mac {
        println!(
            "note: the backup's MAC address is used by another VM here, so {new} gets a new one.\n      \
             If the guest ties its network to the MAC it may have no network until fixed inside."
        );
    }

    // New volume names; refuse to overwrite.
    let mut names = Vec::new();
    for l in &m.disks {
        let t = l.target.as_deref().unwrap_or("x");
        let vol = format!("{new}-{t}.{}", ext(&l.format));
        if v.vol_path(pool, &vol).is_ok() {
            return Err((1, format!("pool {pool} already has {vol}")));
        }
        names.push(vol);
    }

    // Base images must sit at their old path: the disk files point there.
    let mut missing = Vec::new();
    for b in &m.bases {
        if v.vol_exists(&b.path) {
            println!("  base {} is there, kept", b.path);
            continue;
        }
        let p = Path::new(&b.path);
        let same_dir = v
            .pool_dir(&b.pool)
            .is_ok_and(|d| Path::new(&d) == p.parent().unwrap_or(Path::new("/")));
        let same_name = p.file_name().and_then(|f| f.to_str()) == Some(b.vol.as_str());
        if !same_dir || !same_name {
            return Err((
                1,
                format!(
                    "base image {} is missing and pool {} cannot put it back at that path",
                    b.path, b.pool
                ),
            ));
        }
        missing.push(b);
    }

    if v.is_dry_run() {
        for b in &missing {
            println!("[dry-run] upload {} -> {}", b.stored.file, b.path);
        }
        for (l, n) in m.disks.iter().zip(&names) {
            println!("[dry-run] upload {} -> pool {pool} / {n}", l.stored.file);
        }
        let mac = if drop_mac { "new MAC" } else { "same MAC" };
        println!("[dry-run] define {new} (new UUID, {mac})");
        return Ok(());
    }

    let tmp = sys::TempDir::new("restore").map_err(fail)?;
    let mut made: Vec<String> = Vec::new();
    let res = (|| -> Result<(), String> {
        for b in &missing {
            upload(v, folder, b, &b.pool, &b.vol, &tmp.0)?;
            made.push(b.path.clone());
        }
        let mut map = HashMap::new();
        for (l, vol) in m.disks.iter().zip(&names) {
            upload(v, folder, l, pool, vol, &tmp.0)?;
            let p = v.vol_path(pool, vol)?;
            made.push(p.clone());
            map.insert(l.target.clone().unwrap_or_default(), p);
        }
        let new_xml = xmledit::as_new_vm(&xml, new, &map, drop_mac)?;
        let f = tmp.0.join("domain.xml");
        sys::write_private_file(&f, new_xml.as_bytes())?;
        v.act(&["define", "--file", sys::path_str(&f)?])?;
        Ok(())
    })();
    if let Err(e) = res {
        for p in made.iter().rev() {
            let _ = v.act(&["vol-delete", "--vol", p]);
        }
        return Err((1, e));
    }
    println!("{new} restored from {} (VM {})", folder.display(), m.vm);
    if start {
        v.act(&["start", "--domain", new]).map_err(fail)?;
        println!("{new} started");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Manifest {
        let l = Layer {
            target: Some("vda".into()),
            path: "/p/box.qcow2".into(),
            pool: "default".into(),
            vol: "box.qcow2".into(),
            format: "qcow2".into(),
            backing: Some("/p/base.qcow2".into()),
            compressed: true,
            stored: Stored {
                file: "disk-vda.qcow2.zst".into(),
                sha256: "ab".into(),
                size: 3,
            },
            used: 7,
        };
        let mut b = l.clone();
        b.target = None;
        b.backing = None;
        b.stored.file = "base-1.qcow2.zst".into();
        Manifest {
            format: 1,
            vm: "box".into(),
            created: "2026-12-05T10:00:00Z".into(),
            domain_xml: Stored {
                file: "domain.xml".into(),
                sha256: "cd".into(),
                size: 1,
            },
            disks: vec![l],
            bases: vec![b],
        }
    }

    #[test]
    fn manifest_round_trip() {
        let text = toml::to_string(&sample()).unwrap();
        let m: Manifest = toml::from_str(&text).unwrap();
        assert_eq!(m.vm, "box");
        assert_eq!(m.disks[0].target.as_deref(), Some("vda"));
        assert_eq!(m.bases[0].target, None);
        assert_eq!(m.bases[0].stored.file, "base-1.qcow2.zst");
        assert_eq!(m.disks[0].used, 0); // not stored
    }

    #[test]
    fn manifest_checks() {
        let d = std::env::temp_dir().join(format!("vmyard-man-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let write = |m: &Manifest| {
            std::fs::write(d.join(MANIFEST), toml::to_string(m).unwrap()).unwrap();
        };
        write(&sample());
        assert!(load(&d).is_ok());
        for bad in ["../x", "/etc/passwd", ".hidden", "a/b", ""] {
            let mut m = sample();
            m.disks[0].stored.file = bad.into();
            write(&m);
            assert!(load(&d).is_err(), "{bad:?}");
        }
        let mut m = sample();
        m.disks[0].target = Some("vda;x".into());
        write(&m);
        assert!(load(&d).is_err());
        let mut m = sample();
        m.disks[0].format = "vmdk".into();
        write(&m);
        assert!(load(&d).is_err());
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn verify_detects_change() {
        let d = std::env::temp_dir().join(format!("vmyard-ver-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("domain.xml"), b"<domain/>").unwrap();
        std::fs::write(d.join("disk-vda.raw"), b"data").unwrap();
        let mut m = sample();
        m.bases.clear();
        m.domain_xml = stored(&d, "domain.xml").unwrap();
        m.disks[0].stored = stored(&d, "disk-vda.raw").unwrap();
        assert!(verify_files(&d, &m).is_ok());
        std::fs::write(d.join("disk-vda.raw"), b"DATA").unwrap();
        assert!(verify_files(&d, &m).is_err());
        std::fs::remove_dir_all(&d).unwrap();
    }
}
