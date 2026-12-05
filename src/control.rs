//! Phase 2: start, stop, force-off, pause, resume, console.

use crate::sys;
use crate::virsh::Virsh;
use crate::vm::validate_name;
use std::time::{Duration, Instant};

/// Check the name and that the VM exists. Returns exit code on error.
fn check(v: &Virsh, name: &str) -> Result<(), i32> {
    if let Err(e) = validate_name(name) {
        eprintln!("error: {e}");
        return Err(2);
    }
    if !v.exists(name) {
        eprintln!("error: no VM named {name:?}");
        return Err(1);
    }
    Ok(())
}

fn done(r: Result<String, String>, msg: &str) -> i32 {
    match r {
        Ok(_) => {
            println!("{msg}");
            0
        }
        Err(e) => {
            eprintln!("error: {e}");
            1
        }
    }
}

pub fn start(v: &Virsh, name: &str) -> i32 {
    if let Err(c) = check(v, name) {
        return c;
    }
    if v.state(name).as_deref() == Ok("running") {
        println!("{name} is already running");
        return 0;
    }
    done(
        v.act(&["start", "--domain", name]),
        &format!("{name} started"),
    )
}

/// Ask the guest to shut down (ACPI). With `wait` > 0, wait up to that many
/// seconds for "shut off".
pub fn stop(v: &Virsh, name: &str, wait: u64) -> i32 {
    if let Err(c) = check(v, name) {
        return c;
    }
    if v.state(name).as_deref() == Ok("shut off") {
        println!("{name} is already shut off");
        return 0;
    }
    if let Err(e) = v.act(&["shutdown", "--domain", name]) {
        eprintln!("error: {e}");
        return 1;
    }
    if wait == 0 {
        println!("{name}: shutdown sent");
        return 0;
    }
    let end = Instant::now() + Duration::from_secs(wait);
    while Instant::now() < end {
        if v.state(name).as_deref() == Ok("shut off") {
            println!("{name} shut off");
            return 0;
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    eprintln!("error: {name} still running after {wait}s (try: vmyard force-off {name})");
    1
}

/// Hard power off. Asks first: the guest can lose unsaved data.
pub fn force_off(v: &Virsh, name: &str, yes: bool) -> i32 {
    if let Err(c) = check(v, name) {
        return c;
    }
    if v.state(name).as_deref() == Ok("shut off") {
        println!("{name} is already shut off");
        return 0;
    }
    if !sys::confirm(
        &format!("Force off {name}? Unsaved data in the VM is lost."),
        yes,
    ) {
        println!("Cancelled");
        return 1;
    }
    done(
        v.act(&["destroy", "--domain", name]),
        &format!("{name} forced off"),
    )
}

pub fn pause(v: &Virsh, name: &str) -> i32 {
    if let Err(c) = check(v, name) {
        return c;
    }
    done(
        v.act(&["suspend", "--domain", name]),
        &format!("{name} paused"),
    )
}

pub fn resume(v: &Virsh, name: &str) -> i32 {
    if let Err(c) = check(v, name) {
        return c;
    }
    done(
        v.act(&["resume", "--domain", name]),
        &format!("{name} resumed"),
    )
}

/// Serial console in this terminal. Leave with Ctrl+].
pub fn console(v: &Virsh, name: &str) -> i32 {
    if let Err(c) = check(v, name) {
        return c;
    }
    println!("Console of {name}. Leave with Ctrl+]");
    match sys::run_interactive(
        "virsh",
        &["-c", v.uri().as_str(), "console", "--domain", name],
    ) {
        Ok(true) => 0,
        Ok(false) => 1,
        Err(e) => {
            eprintln!("error: {e}");
            1
        }
    }
}
