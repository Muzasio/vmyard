//! Phase 5: `image import` (base images into a pool) and `create --preset`.

use crate::Uri;
use crate::preset::{self, Preset};
use crate::sys;
use crate::virsh::Virsh;
use crate::vm::validate_name;
use std::path::{Path, PathBuf};
use std::time::Duration;

const QCOW2_MAGIC: &[u8; 4] = b"QFI\xfb";

/// Volume name: simple word ending in .qcow2.
fn check_vol_name(n: &str) -> Result<(), String> {
    let ok = n.len() <= 64
        && n.len() > ".qcow2".len()
        && n.ends_with(".qcow2")
        && !n.starts_with('-')
        && !n.starts_with('.')
        && n.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if ok {
        Ok(())
    } else {
        Err(format!(
            "image name {n:?}: use A-Z a-z 0-9 . _ - and end with .qcow2"
        ))
    }
}

fn is_qcow2(path: &Path) -> Result<bool, String> {
    use std::io::Read;
    let mut f = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut head = [0u8; 4];
    Ok(f.read_exact(&mut head).is_ok() && &head == QCOW2_MAGIC)
}

/// Copy a local qcow2 file into a libvirt pool (through libvirt, no sudo).
pub fn image_import(v: &Virsh, file: &Path, name: &str, pool: &str) -> i32 {
    if let Err(e) = check_vol_name(name) {
        eprintln!("error: {e}");
        return 2;
    }
    if validate_name(pool).is_err() {
        eprintln!("error: bad pool name {pool:?}");
        return 2;
    }
    let meta = match std::fs::metadata(file) {
        Ok(m) if m.is_file() => m,
        _ => {
            eprintln!("error: {} is not a file", file.display());
            return 2;
        }
    };
    match is_qcow2(file) {
        Ok(true) => {}
        Ok(false) => {
            eprintln!("error: {} is not a qcow2 image", file.display());
            return 2;
        }
        Err(e) => {
            eprintln!("error: {e}");
            return 1;
        }
    }
    if v.vol_path(pool, name).is_ok() {
        eprintln!("error: pool {pool} already has {name}");
        return 1;
    }
    let Some(file_s) = file.to_str() else {
        eprintln!("error: file path is not UTF-8");
        return 2;
    };
    let size = meta.len().to_string();
    // Raw volume of the exact file size; pool-refresh then detects qcow2.
    let steps: [&[&str]; 3] = [
        &[
            "vol-create-as",
            "--pool",
            pool,
            "--name",
            name,
            "--capacity",
            &size,
            "--format",
            "raw",
        ],
        &[
            "vol-upload",
            "--pool",
            pool,
            "--vol",
            name,
            "--file",
            file_s,
        ],
        &["pool-refresh", "--pool", pool],
    ];
    println!(
        "Uploading {} ({}) to pool {pool} ...",
        file.display(),
        crate::vm::gib(meta.len())
    );
    for s in steps {
        if let Err(e) = v.act(s) {
            eprintln!("error: {e}");
            return 1;
        }
    }
    println!("Image {name} is in pool {pool}");
    0
}

pub fn image_list(v: &Virsh, pool: &str) -> i32 {
    if validate_name(pool).is_err() {
        eprintln!("error: bad pool name {pool:?}");
        return 2;
    }
    match v.vol_list(pool) {
        Ok(vols) => {
            for (n, p) in vols {
                println!("{n:<40} {p}");
            }
            0
        }
        Err(e) => {
            eprintln!("error: {e}");
            1
        }
    }
}

/// Public key text: one line, known type, safe for YAML in double quotes.
fn check_pubkey(k: &str) -> Result<String, String> {
    let k = k.trim();
    let types = [
        "ssh-ed25519 ",
        "ssh-rsa ",
        "ecdsa-sha2-",
        "sk-ssh-ed25519@openssh.com ",
    ];
    if k.lines().count() != 1
        || !types.iter().any(|t| k.starts_with(t))
        || k.chars().any(|c| c.is_control() || c == '"' || c == '\\')
        || k.len() > 2000
    {
        return Err("SSH key: must be one OpenSSH public key line".into());
    }
    Ok(k.to_string())
}

/// Path of the private key and the public key text.
fn ssh_key(p: &Preset) -> Result<(Option<PathBuf>, String), String> {
    if p.ssh_key == "auto" {
        let dir = sys::config_dir()?.join("ssh");
        sys::make_private_dir(&dir)?;
        let key = dir.join("id_ed25519");
        let key_s = key.to_str().ok_or("config path is not UTF-8")?;
        if !key.exists() {
            let r = sys::run(
                "ssh-keygen",
                &["-q", "-t", "ed25519", "-N", "", "-C", "vmyard", "-f", key_s],
                Duration::from_secs(30),
            )?;
            if !r.ok {
                return Err(format!("ssh-keygen failed: {}", r.stderr.trim()));
            }
            println!("Made SSH key {key_s}");
        }
        let pubk = std::fs::read_to_string(dir.join("id_ed25519.pub"))
            .map_err(|e| format!("cannot read vmyard public key: {e}"))?;
        return Ok((Some(key), check_pubkey(&pubk)?));
    }
    let path = match p.ssh_key.strip_prefix("~/") {
        Some(rest) => PathBuf::from(std::env::var_os("HOME").ok_or("HOME is not set")?).join(rest),
        None => PathBuf::from(&p.ssh_key),
    };
    if path.extension().and_then(|e| e.to_str()) != Some("pub") {
        return Err("ssh_key must be \"auto\" or a path to a .pub file".into());
    }
    let pubk = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok((Some(path.with_extension("")), check_pubkey(&pubk)?))
}

/// cloud-init user-data. Values are already validated (no quotes, no newlines).
pub fn user_data(host: &str, user: &str, pubkey: &str) -> String {
    format!(
        "#cloud-config\n\
         hostname: {host}\n\
         users:\n  \
           - name: {user}\n    \
             groups: [wheel]\n    \
             sudo: \"ALL=(ALL) NOPASSWD:ALL\"\n    \
             shell: /bin/bash\n    \
             lock_passwd: true\n    \
             ssh_authorized_keys:\n      \
               - \"{pubkey}\"\n\
         ssh_pwauth: false\n\
         disable_root: true\n"
    )
}

/// virt-install `--network` value.
/// system: the libvirt network itself.
/// session: a session has no libvirt networks, so the VM joins the Linux
/// bridge of the system network with that name (qemu-bridge-helper; the
/// bridge must be allowed in /etc/qemu/bridge.conf).
fn net_arg(v: &Virsh, network: &str) -> Result<String, String> {
    if v.uri() == Uri::System {
        return Ok(format!("network={network},model=virtio"));
    }
    let br = Virsh::new(Uri::System).net_bridge(network).map_err(|e| {
        format!(
            "session VMs use the bridge of system network {network}, \
             but it cannot be read: {e}"
        )
    })?;
    if !bridge_allowed(&br) {
        return Err(format!(
            "bridge {br} is not allowed for user VMs: add the line \
             \"allow {br}\" to /etc/qemu/bridge.conf (needs root)"
        ));
    }
    Ok(format!("bridge={br},model=virtio"))
}

/// `allow <br>` or `allow all` in qemu-bridge-helper's config.
fn bridge_allowed(br: &str) -> bool {
    std::fs::read_to_string("/etc/qemu/bridge.conf")
        .map(|t| bridge_conf_allows(&t, br))
        .unwrap_or(false)
}

fn bridge_conf_allows(text: &str, br: &str) -> bool {
    text.lines().any(|l| {
        let mut w = l.split_whitespace();
        w.next() == Some("allow") && matches!(w.next(), Some(x) if x == br || x == "all")
    })
}

/// cloud-init network config: DHCP on every e* NIC (eth0, ens3, enp1s0), no
/// MAC match, so clones and restores with a new MAC still get an IP.
/// The ID is the glob too: cloud-init's networkd renderer (Arch) writes the ID
/// as `Name=` and ignores `match`; netplan (Ubuntu) uses `match`.
pub const NETWORK_CONFIG: &str = "version: 2\n\
ethernets:\n  \
  \"e*\":\n    \
    match:\n      \
      name: \"e*\"\n    \
    dhcp4: true\n";

/// virt-install splits options on ',' so paths must not contain one.
fn no_comma(what: &str, s: &str) -> Result<(), String> {
    if s.contains(',') {
        Err(format!(
            "{what} path has a ',' which virt-install cannot take: {s}"
        ))
    } else {
        Ok(())
    }
}

pub fn create(v: &Virsh, name: &str, preset_name: &str, dry_run: bool) -> i32 {
    match create_inner(v, name, preset_name, dry_run) {
        Ok(()) => 0,
        Err((code, e)) => {
            eprintln!("error: {e}");
            code
        }
    }
}

fn create_inner(
    v: &Virsh,
    name: &str,
    preset_name: &str,
    dry_run: bool,
) -> Result<(), (i32, String)> {
    let bad = |e: String| (2, e);
    let fail = |e: String| (1, e);
    validate_name(name).map_err(bad)?;
    let p = preset::load(preset_name).map_err(bad)?;
    if v.exists(name) {
        return Err((1, format!("a VM named {name:?} already exists")));
    }
    if !v.active_pools().unwrap_or_default().contains(&p.pool) {
        return Err(fail(format!(
            "pool {} is not there or not running on {} \
             (see: vmyard --uri {} storage pools; or set pool in the preset)",
            p.pool,
            v.uri().as_str(),
            if v.uri() == Uri::System {
                "system"
            } else {
                "session"
            }
        )));
    }
    let base = v.vol_path(&p.pool, &p.image).map_err(|e| {
        fail(format!(
            "base image {} in pool {}: {e} (use: vmyard image import)",
            p.image, p.pool
        ))
    })?;
    no_comma("base image", &base).map_err(fail)?;
    let (key, pubkey) = ssh_key(&p).map_err(fail)?;
    // Fail before writing anything if the network cannot be used.
    net_arg(v, &p.network).map_err(fail)?;

    // user-data in a private temp dir; virt-install reads it, then we delete it.
    let tmp = sys::cache_dir()
        .map_err(fail)?
        .join(format!("create-{name}-{}", std::process::id()));
    sys::make_private_dir(&tmp).map_err(fail)?;
    let ud = tmp.join("user-data");
    let result = (|| {
        sys::write_private_file(&ud, user_data(name, &p.user, &pubkey).as_bytes())?;
        let ud_s = ud.to_str().ok_or("cache path is not UTF-8")?;
        no_comma("cache", ud_s)?;
        let disk = format!(
            "pool={},size={},backing_store={base},backing_format=qcow2,format=qcow2,bus=virtio",
            p.pool, p.disk_gib
        );
        let net = net_arg(v, &p.network)?;
        let (cpus, mem) = (p.vcpus.to_string(), p.memory_mib.to_string());
        // Network matched by interface name, not MAC: clones and restores
        // (new MAC) still get DHCP.
        let nc = tmp.join("network-config");
        sys::write_private_file(&nc, NETWORK_CONFIG.as_bytes())?;
        let nc_s = nc.to_str().ok_or("cache path is not UTF-8")?;
        let ci = format!("user-data={ud_s},network-config={nc_s}");
        let args = [
            "--connect",
            v.uri().as_str(),
            "--name",
            name,
            "--vcpus",
            &cpus,
            "--memory",
            &mem,
            "--os-variant",
            &p.os_variant,
            "--import",
            "--disk",
            &disk,
            "--network",
            &net,
            "--cloud-init",
            &ci,
            "--graphics",
            "none",
            "--console",
            "pty,target_type=serial",
            "--noautoconsole",
        ];
        if dry_run {
            println!("[dry-run] virt-install {}", args.join(" "));
            return Ok(());
        }
        println!("Creating {name} from preset {preset_name} ...");
        let r = sys::run("virt-install", &args, Duration::from_secs(600))?;
        if !r.ok {
            let msg = r
                .stderr
                .lines()
                .rev()
                .find(|l| !l.trim().is_empty())
                .unwrap_or("virt-install failed");
            return Err(msg.trim().to_string());
        }
        Ok(())
    })();
    let _ = std::fs::remove_dir_all(&tmp);
    result.map_err(fail)?;
    if dry_run {
        return Ok(());
    }
    if let Err(e) = v.set_guest_user(name, &p.user) {
        eprintln!("warning: could not store guest user: {e}");
    }
    println!("{name} created and booting. cloud-init sets it up (about 1 min).");
    println!("Get the IP:  vmyard info {name}");
    if let Some(k) = key {
        println!("Log in:      ssh -i {} {}@<IP>", k.display(), p.user);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vol_names() {
        assert!(check_vol_name("arch-cloud.qcow2").is_ok());
        for n in [
            "arch.img",
            ".qcow2",
            "../x.qcow2",
            "a b.qcow2",
            "-x.qcow2",
            "a,b.qcow2",
        ] {
            assert!(check_vol_name(n).is_err(), "{n}");
        }
    }

    #[test]
    fn pubkeys() {
        assert!(check_pubkey("ssh-ed25519 AAAAC3Nza vmyard\n").is_ok());
        for k in [
            "",
            "hello",
            "ssh-ed25519 AAA\nssh-rsa BBB",
            "ssh-ed25519 AAA \"x\"",
            "ssh-ed25519 AAA\\n",
        ] {
            assert!(check_pubkey(k).is_err(), "{k:?}");
        }
    }

    #[test]
    fn user_data_shape() {
        let u = user_data("box1", "tester", "ssh-ed25519 AAA vmyard");
        assert!(u.starts_with("#cloud-config\n"));
        assert!(u.contains("hostname: box1\n"));
        assert!(u.contains("  - name: tester\n"));
        assert!(u.contains("      - \"ssh-ed25519 AAA vmyard\"\n"));
        assert!(u.contains("ssh_pwauth: false"));
    }

    #[test]
    fn bridge_conf() {
        assert!(bridge_conf_allows("allow virbr0\n", "virbr0"));
        assert!(bridge_conf_allows("# x\n  allow   all\n", "br9"));
        assert!(!bridge_conf_allows("allow virbr0\n", "virbr1"));
        assert!(!bridge_conf_allows(
            "#allow virbr0\ndeny virbr0\n",
            "virbr0"
        ));
        assert!(!bridge_conf_allows("allow virbr00\n", "virbr0"));
    }

    #[test]
    fn network_config_shape() {
        assert_eq!(
            NETWORK_CONFIG,
            "version: 2\nethernets:\n  \"e*\":\n    match:\n      name: \"e*\"\n    dhcp4: true\n"
        );
    }

    #[test]
    fn comma_rejected() {
        assert!(no_comma("x", "/a,b").is_err());
        assert!(no_comma("x", "/a/b").is_ok());
    }

    #[test]
    fn qcow2_magic() {
        let d = std::env::temp_dir().join(format!("vmyard-test-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let good = d.join("g");
        let bad = d.join("b");
        std::fs::write(&good, b"QFI\xfb\0\0\0\x03rest").unwrap();
        std::fs::write(&bad, b"nope").unwrap();
        assert!(is_qcow2(&good).unwrap());
        assert!(!is_qcow2(&bad).unwrap());
        std::fs::remove_dir_all(&d).unwrap();
    }
}
