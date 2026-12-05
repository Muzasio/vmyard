//! Phase 3: snapshots (list, create, revert, delete).

use crate::sys;
use crate::virsh::Virsh;
use crate::vm::validate_name;

/// Snapshot names follow the same rule as VM names.
fn check(v: &Virsh, vm: &str, snap: Option<&str>) -> Result<(), i32> {
    for n in std::iter::once(vm).chain(snap) {
        if let Err(e) = validate_name(n) {
            eprintln!("error: {e}");
            return Err(2);
        }
    }
    if !v.exists(vm) {
        eprintln!("error: no VM named {vm:?}");
        return Err(1);
    }
    Ok(())
}

fn has_snap(v: &Virsh, vm: &str, snap: &str) -> Result<bool, String> {
    Ok(v.snapshots(vm)?.iter().any(|s| s == snap))
}

pub fn list(v: &Virsh, vm: &str) -> i32 {
    if let Err(c) = check(v, vm, None) {
        return c;
    }
    match v.snapshot_table(vm) {
        Ok(rows) if rows.is_empty() => {
            println!("{vm}: no snapshots");
            0
        }
        Ok(rows) => {
            let w = rows.iter().map(|r| r.0.len()).max().unwrap_or(4).max(4);
            println!("{:<w$}  {:<26}  VM STATE", "NAME", "CREATED");
            for (n, t, s) in rows {
                println!("{n:<w$}  {t:<26}  {s}");
            }
            0
        }
        Err(e) => {
            eprintln!("error: {e}");
            1
        }
    }
}

pub fn create(v: &Virsh, vm: &str, snap: &str, description: Option<&str>) -> i32 {
    if let Err(c) = check(v, vm, Some(snap)) {
        return c;
    }
    match has_snap(v, vm, snap) {
        Ok(true) => {
            eprintln!("error: {vm} already has a snapshot named {snap:?}");
            return 1;
        }
        Ok(false) => {}
        Err(e) => {
            eprintln!("error: {e}");
            return 1;
        }
    }
    eject_missing_media(v, vm);
    let mut args = vec!["snapshot-create-as", "--domain", vm, "--name", snap];
    if let Some(d) = description {
        if d.chars().any(char::is_control) || d.len() > 200 {
            eprintln!("error: description: max 200 chars, no control chars");
            return 2;
        }
        args.extend_from_slice(&["--description", d]);
    }
    match v.act(&args) {
        Ok(_) => {
            println!("Snapshot {snap:?} of {vm} created");
            0
        }
        Err(e) => {
            eprintln!("error: {e}");
            1
        }
    }
}

/// Go back to a snapshot. Asks first: changes since then are lost.
pub fn revert(v: &Virsh, vm: &str, snap: &str, yes: bool) -> i32 {
    if let Err(c) = check(v, vm, Some(snap)) {
        return c;
    }
    match has_snap(v, vm, snap) {
        Ok(true) => {}
        Ok(false) => {
            eprintln!("error: {vm} has no snapshot named {snap:?}");
            return 1;
        }
        Err(e) => {
            eprintln!("error: {e}");
            return 1;
        }
    }
    if !sys::confirm(
        &format!("Revert {vm} to {snap:?}? All changes since that snapshot are lost."),
        yes,
    ) {
        println!("Cancelled");
        return 1;
    }
    match v.act(&["snapshot-revert", "--domain", vm, "--snapshotname", snap]) {
        Ok(_) => {
            println!("{vm} reverted to {snap:?}");
            0
        }
        Err(e) => {
            eprintln!("error: {e}");
            if let Ok(st) = v.state(vm) {
                eprintln!("{vm} is now {st}");
            }
            if e.contains("Cannot access storage file") {
                eprintln!(
                    "hint: the snapshot points to a file that is gone (often the \
                     cloud-init CD of a new VM); this snapshot cannot be used"
                );
            }
            1
        }
    }
}

/// Eject CD drives whose file is gone (virt-install deletes its cloud-init
/// ISO after the first boot). Empty drives ("(empty)") are skipped. A snapshot that still points to the missing
/// file can never be reverted. Only a sure "not found" counts: a file
/// vmyard may not read (permission) is left alone.
fn eject_missing_media(v: &Virsh, vm: &str) {
    let Ok(disks) = v.disks(vm) else { return };
    for d in disks
        .iter()
        .filter(|d| d.device == "cdrom" && d.source.starts_with('/'))
        .filter(|d| matches!(std::path::Path::new(&d.source).try_exists(), Ok(false)))
    {
        match v.act(&[
            "change-media",
            "--domain",
            vm,
            "--path",
            &d.target,
            "--eject",
            "--force",
            "--current",
        ]) {
            Ok(_) => println!("Ejected {} (file is gone: {})", d.target, d.source),
            Err(e) => eprintln!("warning: could not eject {}: {e}", d.target),
        }
    }
}

pub fn delete(v: &Virsh, vm: &str, snap: &str, yes: bool) -> i32 {
    if let Err(c) = check(v, vm, Some(snap)) {
        return c;
    }
    match has_snap(v, vm, snap) {
        Ok(true) => {}
        Ok(false) => {
            eprintln!("error: {vm} has no snapshot named {snap:?}");
            return 1;
        }
        Err(e) => {
            eprintln!("error: {e}");
            return 1;
        }
    }
    if !sys::confirm(&format!("Delete snapshot {snap:?} of {vm}?"), yes) {
        println!("Cancelled");
        return 1;
    }
    match v.act(&["snapshot-delete", "--domain", vm, "--snapshotname", snap]) {
        Ok(_) => {
            println!("Snapshot {snap:?} of {vm} deleted");
            0
        }
        Err(e) => {
            eprintln!("error: {e}");
            1
        }
    }
}
