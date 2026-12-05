//! Phase 8b: storage pools, unused (orphan) volumes, delete, compact.

use crate::preset::{self, word};
use crate::sys;
use crate::usage;
use crate::virsh::Virsh;
use crate::vm::gib;
use std::time::Duration;

fn report(r: Result<(), (i32, String)>) -> i32 {
    match r {
        Ok(()) => 0,
        Err((c, e)) if e == "Cancelled" => {
            println!("Cancelled");
            c
        }
        Err((c, e)) => {
            eprintln!("error: {e}");
            c
        }
    }
}

fn fail(e: String) -> (i32, String) {
    (1, e)
}

pub fn pools(v: &Virsh) -> i32 {
    report((|| {
        println!(
            "{:<18} {:<9} {:>10} {:>10} {:>10}  FOLDER",
            "POOL", "STATE", "SIZE", "USED", "FREE"
        );
        for p in v.pool_names().map_err(fail)? {
            let info = v
                .table(&["pool-info", "--pool", &p, "--bytes"])
                .unwrap_or_default();
            let get = |k: &str| {
                info.lines()
                    .filter_map(|l| l.split_once(':'))
                    .find(|(a, _)| a.trim() == k)
                    .map(|(_, b)| b.trim().to_string())
                    .unwrap_or_default()
            };
            let size = |k: &str| {
                get(k)
                    .parse::<u64>()
                    .map(gib)
                    .unwrap_or_else(|_| "-".into())
            };
            let dir = v.pool_dir(&p).unwrap_or_else(|_| "-".into());
            println!(
                "{p:<18} {:<9} {:>10} {:>10} {:>10}  {dir}",
                get("State"),
                size("Capacity"),
                size("Allocation"),
                size("Available")
            );
        }
        Ok(())
    })())
}

/// Volumes no VM uses and no overlay builds on.
pub fn orphans(v: &Virsh) -> i32 {
    report((|| {
        let u = usage::scan(v).map_err(fail)?;
        // Base images named in presets are kept for `create`.
        let preset_images: Vec<(String, String, String)> = preset::all()
            .unwrap_or_default()
            .into_iter()
            .filter_map(|(n, p)| p.ok().map(|p| (n, p.pool, p.image)))
            .collect();
        let list = u.orphans();
        if list.is_empty() {
            println!("No unused volumes in active pools");
            return Ok(());
        }
        println!("Volumes no VM uses (and no other disk builds on):");
        println!(
            "{:<16} {:<40} {:>9} {:>9}  NOTE",
            "POOL", "VOLUME", "USED", "SIZE"
        );
        let mut total = 0;
        for o in list {
            let note = preset_images
                .iter()
                .filter(|(_, pool, img)| *pool == o.pool && *img == o.name)
                .map(|(n, _, _)| format!("base of preset {n}"))
                .collect::<Vec<_>>()
                .join(", ");
            if note.is_empty() {
                total += o.allocation;
            }
            println!(
                "{:<16} {:<40} {:>9} {:>9}  {note}",
                o.pool,
                o.name,
                gib(o.allocation),
                gib(o.capacity)
            );
        }
        println!(
            "Space held by unused volumes (not counting preset bases): {}",
            gib(total)
        );
        println!("Delete one: vmyard storage delete POOL VOLUME");
        Ok(())
    })())
}

fn find<'a>(u: &'a usage::Usage, pool: &str, vol: &str) -> Result<&'a usage::Vol, (i32, String)> {
    u.vols
        .iter()
        .find(|x| x.pool == pool && x.name == vol)
        .ok_or_else(|| (1, format!("pool {pool} has no volume {vol:?}")))
}

fn check_names(pool: &str, vol: &str) -> Result<(), (i32, String)> {
    word("pool", pool).map_err(|e| (2, e))?;
    word("volume", vol).map_err(|e| (2, e))
}

pub fn delete(v: &Virsh, pool: &str, vol: &str, yes: bool) -> i32 {
    report((|| {
        check_names(pool, vol)?;
        let u = usage::scan(v).map_err(fail)?;
        let x = find(&u, pool, vol)?;
        if !x.is_disk_image() {
            return Err((
                1,
                format!(
                    "{vol} is a {} ({}), not a disk image; vmyard only deletes disk images",
                    x.kind, x.format
                ),
            ));
        }
        if let Some(why) = u.keep_reason(&x.path, "") {
            return Err((1, format!("{vol} is in use: {why}")));
        }
        if !sys::confirm(
            &format!("Delete volume {pool}/{vol} ({})?", gib(x.allocation)),
            yes,
        ) {
            return Err((1, "Cancelled".into()));
        }
        v.act(&["vol-delete", "--pool", pool, "--vol", vol])
            .map_err(fail)?;
        println!("Volume {pool}/{vol} deleted");
        Ok(())
    })())
}

/// Rewrite a qcow2 volume to drop unused space (`qemu-img convert`).
/// Goes through libvirt: download, convert here, upload. Refuses volumes
/// with a backing file, overlays on top, internal snapshots, or a running VM.
pub fn compact(v: &Virsh, pool: &str, vol: &str, yes: bool) -> i32 {
    report((|| {
        check_names(pool, vol)?;
        let u = usage::scan(v).map_err(fail)?;
        let x = find(&u, pool, vol)?;
        if x.format != "qcow2" {
            return Err((1, format!("{vol} is {}, only qcow2 is compacted", x.format)));
        }
        if x.backing.is_some() {
            return Err((
                1,
                format!("{vol} is built on a base image; compacting it is not supported"),
            ));
        }
        if let Some(over) = u.by_overlay.get(&x.path) {
            return Err((
                1,
                format!("{vol} is the base of {}; not compacted", over.join(", ")),
            ));
        }
        for vm in u.by_vm.get(&x.path).into_iter().flatten() {
            if v.state(vm).map_err(fail)? != "shut off" {
                return Err((1, format!("VM {vm} uses {vol} and is not shut off")));
            }
        }
        for vm in u.by_vm.get(&x.path).into_iter().flatten() {
            if !v.snapshots(vm).unwrap_or_default().is_empty() {
                return Err((
                    1,
                    format!("VM {vm} has snapshots; compacting would drop them"),
                ));
            }
        }
        if v.is_dry_run() {
            println!(
                "[dry-run] download {}, qemu-img convert, upload back",
                x.path
            );
            return Ok(());
        }
        // Work folder is kept if anything fails after the old volume is gone.
        let (stamp, _) = sys::utc_now();
        let work = sys::cache_dir()
            .map_err(fail)?
            .join(format!("compact-{vol}-{stamp}"));
        sys::make_private_dir(&work).map_err(fail)?;
        let old = work.join("old.qcow2");
        let new = work.join("new.qcow2");
        let (old_s, new_s) = (
            sys::path_str(&old).map_err(fail)?.to_string(),
            sys::path_str(&new).map_err(fail)?.to_string(),
        );
        let cleanup = || {
            let _ = std::fs::remove_dir_all(&work);
        };
        println!("Copying {} to {} ...", x.path, work.display());
        if let Err(e) = v.act_long(&[
            "vol-download",
            "--vol",
            &x.path,
            "--file",
            &old_s,
            "--sparse",
        ]) {
            cleanup();
            return Err(fail(e));
        }
        let info = sys::run(
            "qemu-img",
            &["info", "--output=json", "--", &old_s],
            Duration::from_secs(60),
        )
        .map_err(fail)?;
        if info.stdout.contains("\"snapshots\"") {
            cleanup();
            return Err((1, format!("{vol} holds internal snapshots; not compacted")));
        }
        println!("Rewriting ...");
        if let Err(e) = sys::run_long(
            "qemu-img",
            &["convert", "-p", "-O", "qcow2", "--", &old_s, &new_s],
        ) {
            cleanup();
            return Err(fail(e));
        }
        let size = |p: &std::path::Path| std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
        let (before, after) = (x.allocation, size(&new));
        println!("Used space: {} -> {}", gib(before), gib(after));
        if after >= before * 95 / 100 {
            cleanup();
            println!("Less than 5% to gain; {vol} left as it is");
            return Ok(());
        }
        if !sys::confirm(
            &format!("Replace {pool}/{vol} with the compacted copy?"),
            yes,
        ) {
            cleanup();
            return Err((1, "Cancelled".into()));
        }
        let cap = after.to_string();
        let steps: [&[&str]; 3] = [
            &["vol-delete", "--pool", pool, "--vol", vol],
            &[
                "vol-create-as",
                "--pool",
                pool,
                "--name",
                vol,
                "--capacity",
                &cap,
                "--format",
                "raw",
            ],
            &[
                "vol-upload",
                "--pool",
                pool,
                "--vol",
                vol,
                "--file",
                &new_s,
                "--sparse",
            ],
        ];
        for s in steps {
            if let Err(e) = v.act_long(s) {
                return Err((
                    1,
                    format!(
                        "{e}. The original copy is kept in {}: upload it back with \
                         vmyard image import or virsh vol-upload",
                        old.display()
                    ),
                ));
            }
        }
        v.act(&["pool-refresh", "--pool", pool]).map_err(fail)?;
        cleanup();
        println!("{pool}/{vol} compacted");
        Ok(())
    })())
}
