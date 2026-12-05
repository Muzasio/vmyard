//! `vmyard doctor`: read-only health checks for KVM + libvirt.

use crate::Uri;
use crate::sys;
use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Ok,
    Warn,
    Fail,
}

pub struct Check {
    pub name: &'static str,
    pub level: Level,
    pub detail: String,
}

fn check(name: &'static str, level: Level, detail: impl Into<String>) -> Check {
    Check {
        name,
        level,
        detail: detail.into(),
    }
}

const GIB: u64 = 1024 * 1024 * 1024;
const DISK_WARN: u64 = 20 * GIB;
const DISK_FAIL: u64 = 5 * GIB;

/// Run every check. Returns process exit code (1 if any check failed).
pub fn run(uri: Uri) -> i32 {
    let checks = vec![
        cpu_virt(),
        kvm_module(),
        dev_kvm(),
        tool("virsh", true),
        tool("qemu-img", true),
        tool("virt-install", false),
        tool("virt-viewer", false),
        libvirt_group(uri),
        libvirt_daemon(uri),
        disk_space(uri),
    ];
    print_report(&checks);
    if checks.iter().any(|c| c.level == Level::Fail) {
        1
    } else {
        0
    }
}

fn print_report(checks: &[Check]) {
    for c in checks {
        let tag = match c.level {
            Level::Ok => "OK  ",
            Level::Warn => "WARN",
            Level::Fail => "FAIL",
        };
        println!("[{tag}] {:<14} {}", c.name, c.detail);
    }
    let fails = checks.iter().filter(|c| c.level == Level::Fail).count();
    let warns = checks.iter().filter(|c| c.level == Level::Warn).count();
    println!(
        "\n{} checks: {fails} failed, {warns} warnings",
        checks.len()
    );
}

// ---------- checks ----------

fn cpu_virt() -> Check {
    match fs::read_to_string("/proc/cpuinfo") {
        Ok(text) => match cpu_virt_flag(&text) {
            Some(f) => check("cpu-virt", Level::Ok, format!("{f} flag found")),
            None => check(
                "cpu-virt",
                Level::Fail,
                "no vmx/svm flag: enable virtualization in BIOS/UEFI",
            ),
        },
        Err(e) => check(
            "cpu-virt",
            Level::Warn,
            format!("cannot read /proc/cpuinfo: {e}"),
        ),
    }
}

/// Find "vmx" (Intel) or "svm" (AMD) in cpuinfo flags.
pub fn cpu_virt_flag(cpuinfo: &str) -> Option<&'static str> {
    for line in cpuinfo.lines() {
        let Some((key, val)) = line.split_once(':') else {
            continue;
        };
        if key.trim() != "flags" {
            continue;
        }
        for f in val.split_whitespace() {
            match f {
                "vmx" => return Some("vmx"),
                "svm" => return Some("svm"),
                _ => {}
            }
        }
    }
    None
}

fn kvm_module() -> Check {
    let has = |m: &str| Path::new("/sys/module").join(m).exists();
    if !has("kvm") {
        return check("kvm-module", Level::Fail, "kvm module not loaded");
    }
    match (has("kvm_intel"), has("kvm_amd")) {
        (true, _) => check("kvm-module", Level::Ok, "kvm + kvm_intel loaded"),
        (_, true) => check("kvm-module", Level::Ok, "kvm + kvm_amd loaded"),
        _ => check(
            "kvm-module",
            Level::Fail,
            "kvm loaded, but no kvm_intel/kvm_amd",
        ),
    }
}

fn dev_kvm() -> Check {
    let p = Path::new("/dev/kvm");
    if !p.exists() {
        return check("dev-kvm", Level::Fail, "/dev/kvm missing");
    }
    // Opening /dev/kvm does nothing by itself; it only tests access.
    match OpenOptions::new().read(true).write(true).open(p) {
        Ok(_) => check("dev-kvm", Level::Ok, "/dev/kvm read+write"),
        Err(e) => check(
            "dev-kvm",
            Level::Warn,
            format!("/dev/kvm not usable by this user: {e}"),
        ),
    }
}

fn tool(name: &'static str, required: bool) -> Check {
    match sys::find_in_path(name) {
        Some(_) => check(name, Level::Ok, "installed"),
        None if required => check(name, Level::Fail, "not found in PATH"),
        None => check(name, Level::Warn, "not found (optional)"),
    }
}

fn libvirt_group(uri: Uri) -> Check {
    if uri == Uri::Session {
        return check("libvirt-group", Level::Ok, "not needed for qemu:///session");
    }
    match sys::run("id", &["-nG"], Duration::from_secs(5)) {
        Ok(r) if r.ok => {
            if in_group(&r.stdout, "libvirt") {
                check("libvirt-group", Level::Ok, "user is in libvirt group")
            } else {
                check(
                    "libvirt-group",
                    Level::Warn,
                    "user not in libvirt group (system VMs may need a password)",
                )
            }
        }
        _ => check("libvirt-group", Level::Warn, "cannot read groups"),
    }
}

/// True if `group` is one of the words in `id -nG` output.
pub fn in_group(id_output: &str, group: &str) -> bool {
    id_output.split_whitespace().any(|g| g == group)
}

fn libvirt_daemon(uri: Uri) -> Check {
    if sys::find_in_path("virsh").is_none() {
        return check("libvirtd", Level::Fail, "virsh missing, cannot test");
    }
    match sys::run(
        "virsh",
        &["-q", "-c", uri.as_str(), "version"],
        Duration::from_secs(15),
    ) {
        Ok(r) if r.ok => check(
            "libvirtd",
            Level::Ok,
            format!("connected to {}", uri.as_str()),
        ),
        Ok(r) => check(
            "libvirtd",
            Level::Fail,
            format!("cannot connect: {}", first_line(&r.stderr)),
        ),
        Err(e) => check("libvirtd", Level::Fail, e),
    }
}

fn first_line(s: &str) -> String {
    s.lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("no message")
        .trim()
        .to_string()
}

fn images_dir(uri: Uri) -> Option<PathBuf> {
    match uri {
        Uri::System => Some(PathBuf::from("/var/lib/libvirt/images")),
        Uri::Session => {
            std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share/libvirt/images"))
        }
    }
}

fn disk_space(uri: Uri) -> Check {
    let Some(dir) = images_dir(uri) else {
        return check("disk-space", Level::Warn, "HOME not set");
    };
    // Measure the nearest folder that exists (images dir may not exist yet).
    let target = dir
        .ancestors()
        .find(|p| p.exists())
        .unwrap_or(Path::new("/"));
    let Some(t) = target.to_str() else {
        return check("disk-space", Level::Warn, "path is not UTF-8");
    };
    match sys::run(
        "df",
        &["-B1", "--output=avail", "--", t],
        Duration::from_secs(5),
    ) {
        Ok(r) if r.ok => match parse_df_avail(&r.stdout) {
            Some(b) => {
                let level = if b < DISK_FAIL {
                    Level::Fail
                } else if b < DISK_WARN {
                    Level::Warn
                } else {
                    Level::Ok
                };
                check(
                    "disk-space",
                    level,
                    format!("{:.1} GiB free for VM images", b as f64 / GIB as f64),
                )
            }
            None => check("disk-space", Level::Warn, "cannot parse df output"),
        },
        _ => check("disk-space", Level::Warn, "df failed"),
    }
}

/// Parse `df -B1 --output=avail` output: header line, then a number.
pub fn parse_df_avail(out: &str) -> Option<u64> {
    out.lines().nth(1)?.trim().parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_intel_and_amd_flags() {
        assert_eq!(cpu_virt_flag("flags\t\t: fpu vme vmx sse"), Some("vmx"));
        assert_eq!(cpu_virt_flag("flags\t: fpu svm"), Some("svm"));
    }

    #[test]
    fn no_flag_and_ignores_other_keys() {
        assert_eq!(cpu_virt_flag("flags : fpu sse\nbugs : vmx_leak"), None);
        assert_eq!(cpu_virt_flag("model name : vmx svm"), None);
        assert_eq!(cpu_virt_flag(""), None);
    }

    #[test]
    fn group_match_is_whole_word() {
        assert!(in_group("wheel libvirt kvm\n", "libvirt"));
        assert!(!in_group("wheel libvirt-qemu\n", "libvirt"));
        assert!(!in_group("", "libvirt"));
    }

    #[test]
    fn df_parse() {
        assert_eq!(parse_df_avail("  Avail\n123456\n"), Some(123456));
        assert_eq!(parse_df_avail("Avail\n"), None);
        assert_eq!(parse_df_avail("Avail\nabc\n"), None);
    }

    #[test]
    fn first_line_skips_blank() {
        assert_eq!(first_line("\n  error: x\nmore"), "error: x");
        assert_eq!(first_line(""), "no message");
    }
}
