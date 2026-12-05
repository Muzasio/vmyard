//! Phase 7: edit, delete, clone.

use crate::backup;
use crate::control;
use crate::guest;
use crate::preset::{check_user, word};
use crate::sys;
use crate::usage;
use crate::virsh::Virsh;
use crate::vm::{gib, validate_name};
use std::path::Path;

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

fn must_exist(v: &Virsh, vm: &str) -> Result<(), (i32, String)> {
    validate_name(vm).map_err(|e| (2, e))?;
    if v.exists(vm) {
        Ok(())
    } else {
        Err((1, format!("no VM named {vm:?}")))
    }
}

#[derive(Default)]
pub struct Edit {
    pub cpus: Option<u32>,
    pub memory_mib: Option<u32>,
    pub autostart: Option<bool>,
    pub guest_user: Option<String>,
    /// "vda=40": grow disk vda to 40 GiB
    pub disks: Vec<String>,
}

/// "vda=40" -> ("vda", 40). Only grows; 1-65536 GiB.
pub fn parse_disk_size(s: &str) -> Result<(String, u64), String> {
    let (t, g) = s
        .split_once('=')
        .ok_or_else(|| format!("--disk {s:?}: use TARGET=GiB, e.g. vda=40"))?;
    word("disk target", t)?;
    let g: u64 = g
        .parse()
        .map_err(|_| format!("--disk {s:?}: size must be a whole number of GiB"))?;
    if !(1..=65536).contains(&g) {
        return Err("--disk size: 1-65536 GiB".into());
    }
    Ok((t.to_string(), g))
}

pub fn edit(v: &Virsh, vm: &str, e: &Edit) -> i32 {
    report(edit_inner(v, vm, e))
}

fn edit_inner(v: &Virsh, vm: &str, e: &Edit) -> Result<(), (i32, String)> {
    must_exist(v, vm)?;
    let bad = |m: String| (2, m);
    // Check everything first, change after.
    if let Some(c) = e.cpus
        && !(1..=512).contains(&c)
    {
        return Err(bad("--cpus: 1-512".into()));
    }
    if let Some(m) = e.memory_mib
        && !(256..=4_194_304).contains(&m)
    {
        return Err(bad("--memory-mib: 256-4194304".into()));
    }
    if let Some(u) = &e.guest_user {
        check_user(u).map_err(bad)?;
    }
    let sizes: Vec<(String, u64)> = e
        .disks
        .iter()
        .map(|s| parse_disk_size(s))
        .collect::<Result<_, _>>()
        .map_err(bad)?;
    let state = v.state(vm).map_err(fail)?;
    let mut grow = Vec::new();
    if !sizes.is_empty() {
        if state != "shut off" {
            return Err((
                1,
                format!("{vm} must be shut off to grow a disk (vmyard stop {vm})"),
            ));
        }
        let xml = v.dumpxml(vm).map_err(fail)?;
        let paths = usage::domain_paths(v, &xml).map_err(fail)?;
        for (t, g) in sizes {
            let (_, _, path) = paths
                .iter()
                .find(|(pt, dev, _)| *pt == t && dev == "disk")
                .ok_or_else(|| (1, format!("{vm} has no disk {t}")))?;
            let cap = v.vol_xml(path).map_err(fail)?.capacity;
            let want = g * 1024 * 1024 * 1024;
            if want <= cap {
                return Err((1, format!("{t} is {}; vmyard only grows disks", gib(cap))));
            }
            grow.push((t, path.clone(), g));
        }
    }

    let d = v.dominfo(vm).map_err(fail)?;
    if let Some(c) = e.cpus {
        let cur: u32 = d.vcpus.parse().unwrap_or(1);
        let n = c.to_string();
        let max = [
            "setvcpus",
            "--domain",
            vm,
            "--count",
            &n,
            "--config",
            "--maximum",
        ];
        let now = ["setvcpus", "--domain", vm, "--count", &n, "--config"];
        // Grow the maximum first; shrink the current count first.
        let order: [&[&str]; 2] = if c >= cur { [&max, &now] } else { [&now, &max] };
        for a in order {
            v.act(a).map_err(fail)?;
        }
        println!("CPUs: {c}");
    }
    if let Some(m) = e.memory_mib {
        let kib = (u64::from(m) * 1024).to_string();
        let max = ["setmaxmem", "--domain", vm, "--size", &kib, "--config"];
        let now = ["setmem", "--domain", vm, "--size", &kib, "--config"];
        let cur = d.max_mem_kib.unwrap_or(0);
        let order: [&[&str]; 2] = if u64::from(m) * 1024 >= cur {
            [&max, &now]
        } else {
            [&now, &max]
        };
        for a in order {
            v.act(a).map_err(fail)?;
        }
        println!("Memory: {m} MiB");
    }
    if let Some(on) = e.autostart {
        let mut a = vec!["autostart", "--domain", vm];
        if !on {
            a.push("--disable");
        }
        v.act(&a).map_err(fail)?;
        println!("Autostart: {}", if on { "on" } else { "off" });
    }
    if let Some(u) = &e.guest_user {
        v.set_guest_user(vm, u).map_err(fail)?;
        println!("Guest user: {u}");
    }
    for (t, path, g) in grow {
        let cap = format!("{g}G");
        v.act(&["vol-resize", "--vol", &path, "--capacity", &cap])
            .map_err(fail)?;
        println!("Disk {t}: {g} GiB");
        println!(
            "  next: start {vm}, then grow the partition and filesystem inside it, e.g.\n  \
             vmyard run {vm} -- sudo growpart /dev/{t} 3\n  \
             vmyard run {vm} -- sudo btrfs filesystem resize max /   (ext4: sudo resize2fs /dev/{t}3)"
        );
    }
    if (e.cpus.is_some() || e.memory_mib.is_some()) && state != "shut off" {
        println!("note: CPU and memory changes apply at the next start of {vm}");
    }
    Ok(())
}

pub struct DeleteOpts<'a> {
    pub keep_disks: bool,
    pub backup: bool,
    pub dir: Option<&'a Path>,
    pub zstd: bool,
}

pub fn delete(v: &Virsh, vm: &str, o: &DeleteOpts, yes: bool) -> i32 {
    report(delete_inner(v, vm, o, yes))
}

fn delete_inner(v: &Virsh, vm: &str, o: &DeleteOpts, yes: bool) -> Result<(), (i32, String)> {
    must_exist(v, vm)?;
    let xml = v.dumpxml(vm).map_err(fail)?;
    let u = usage::scan(v).map_err(fail)?;
    let mut remove = Vec::new();
    println!("Delete {vm}:");
    for (t, dev, path) in usage::domain_paths(v, &xml).map_err(fail)? {
        if dev != "disk" {
            continue;
        }
        let why = if o.keep_disks {
            Some("--keep-disks".to_string())
        } else if !u.in_pool(&path) {
            Some("not in a storage pool".to_string())
        } else {
            u.keep_reason(&path, vm)
        };
        match why {
            Some(w) => println!("  keep    {t:<5} {path}  ({w})"),
            None => {
                println!("  delete  {t:<5} {path}");
                word("disk target", &t).map_err(fail)?;
                remove.push(t);
            }
        }
    }
    let snaps = v.snapshots(vm).unwrap_or_default();
    if !snaps.is_empty() {
        println!("  delete  {} snapshot(s)", snaps.len());
    }
    if o.backup {
        println!("  backup first");
    }
    if v.is_dry_run() {
        println!("[dry-run] nothing changed");
        return Ok(());
    }
    let what = if remove.is_empty() {
        format!("Delete VM {vm} (disks kept)?")
    } else {
        format!(
            "Delete VM {vm} and {} disk(s)? This cannot be undone.",
            remove.len()
        )
    };
    if !sys::confirm(&what, yes) {
        return Err((1, "Cancelled".into()));
    }

    let state = v.state(vm).map_err(fail)?;
    if state != "shut off" {
        // Clean shutdown before a backup; a plain delete just powers off.
        let clean = o.backup && state == "running" && control::stop(v, vm, 120) == 0;
        if !clean {
            v.act(&["destroy", "--domain", vm]).map_err(fail)?;
        }
    }
    if o.backup {
        backup::create_inner(v, vm, o.dir, o.zstd, true)
            .map_err(|(c, e)| (c, format!("backup failed, VM not deleted: {e}")))?;
    }
    let storage = remove.join(",");
    let mut args = vec![
        "undefine",
        "--domain",
        vm,
        "--managed-save",
        "--snapshots-metadata",
        "--checkpoints-metadata",
        "--nvram",
    ];
    if !remove.is_empty() {
        args.extend(["--storage", storage.as_str()]);
    }
    v.act(&args).map_err(fail)?;
    if let Ok(k) = guest::known_hosts_file(vm) {
        let _ = std::fs::remove_file(k);
    }
    println!("{vm} deleted");
    Ok(())
}

/// Full clone with virt-clone (new UUID, MAC, disk copies). Source must be off.
pub fn clone(v: &Virsh, src: &str, new: &str) -> i32 {
    report((|| {
        must_exist(v, src)?;
        validate_name(new).map_err(|e| (2, e))?;
        if v.exists(new) {
            return Err((1, format!("a VM named {new:?} already exists")));
        }
        let state = v.state(src).map_err(fail)?;
        if state != "shut off" {
            return Err((
                1,
                format!("{src} is {state}; shut it off first (vmyard stop {src})"),
            ));
        }
        let args = [
            "--connect",
            v.uri().as_str(),
            "--original",
            src,
            "--name",
            new,
            "--auto-clone",
        ];
        if v.is_dry_run() {
            println!("[dry-run] virt-clone {}", args.join(" "));
            return Ok(());
        }
        sys::run_long("virt-clone", &args).map_err(fail)?;
        println!(
            "{new} cloned from {src} (new UUID and MAC; same hostname and SSH host keys inside)"
        );
        Ok(())
    })())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disk_sizes() {
        assert_eq!(parse_disk_size("vda=40").unwrap(), ("vda".into(), 40));
        for bad in [
            "vda",
            "vda=",
            "vda=0",
            "vda=-1",
            "vda=1.5",
            "v;x=4",
            "=4",
            "vda=99999999",
        ] {
            assert!(parse_disk_size(bad).is_err(), "{bad}");
        }
    }
}
