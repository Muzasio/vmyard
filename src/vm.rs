//! `vmyard list` and `vmyard info NAME` (read-only).

use crate::Uri;
use crate::virsh::Virsh;

/// Allowed VM names: 1-64 chars, letters, digits, `.`, `_`, `-`, `+`;
/// must not start with `-` or `.`.
pub fn validate_name(name: &str) -> Result<(), String> {
    let ok_len = !name.is_empty() && name.len() <= 64;
    let ok_chars = name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '+'));
    let ok_start = !name.starts_with('-') && !name.starts_with('.');
    if ok_len && ok_chars && ok_start {
        Ok(())
    } else {
        Err(format!(
            "invalid VM name {name:?}: use 1-64 of A-Z a-z 0-9 . _ - +, not starting with - or ."
        ))
    }
}

pub fn gib(bytes: u64) -> String {
    format!("{:.1} GiB", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
}

pub fn list(uri: Uri) -> i32 {
    let v = Virsh::new(uri);
    let names = match v.list_names() {
        Ok(n) => n,
        Err(e) => {
            eprintln!("error: {e}");
            return 1;
        }
    };
    if names.is_empty() {
        println!("No VMs on {}", uri.as_str());
        return 0;
    }
    let w = names.iter().map(|n| n.len()).max().unwrap_or(4).max(4);
    println!(
        "{:<w$}  {:<10}  {:>4}  {:>9}  AUTOSTART",
        "NAME", "STATE", "CPU", "MEMORY"
    );
    let mut code = 0;
    for n in &names {
        match v.dominfo(n) {
            Ok(d) => {
                let mem = d.max_mem_kib.map(|k| gib(k * 1024)).unwrap_or("?".into());
                let auto = if d.autostart == "enable" { "yes" } else { "no" };
                println!("{n:<w$}  {:<10}  {:>4}  {mem:>9}  {auto}", d.state, d.vcpus);
            }
            Err(e) => {
                println!("{n:<w$}  (error: {e})");
                code = 1;
            }
        }
    }
    code
}

pub fn info(uri: Uri, name: &str) -> i32 {
    if let Err(e) = validate_name(name) {
        eprintln!("error: {e}");
        return 2;
    }
    let v = Virsh::new(uri);
    let d = match v.dominfo(name) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("error: {e}");
            return 1;
        }
    };
    let mem = d.max_mem_kib.map(|k| gib(k * 1024)).unwrap_or("?".into());
    println!("Name:        {name}");
    println!("UUID:        {}", d.uuid);
    println!("State:       {}", d.state);
    println!("CPUs:        {}", d.vcpus);
    println!("Memory:      {mem}");
    println!("Autostart:   {}", d.autostart);
    println!("Persistent:  {}", d.persistent);

    let ip = if d.state == "running" {
        match v.addresses(name) {
            Ok(a) if !a.is_empty() => a.join(", "),
            Ok(_) => "none (no DHCP lease on a libvirt network)".into(),
            Err(e) => format!("unknown ({e})"),
        }
    } else {
        "- (not running)".into()
    };
    println!("IP:          {ip}");

    println!("\nDisks:");
    match v.disks(name) {
        Ok(disks) if disks.is_empty() => println!("  none"),
        Ok(disks) => {
            for k in disks {
                let size = match (k.allocation, k.capacity) {
                    (Some(a), Some(c)) => format!("{} used / {}", gib(a), gib(c)),
                    _ => "-".into(),
                };
                println!(
                    "  {:<5} {:<6} {:<26} {}",
                    k.target, k.device, size, k.source
                );
            }
        }
        Err(e) => println!("  error: {e}"),
    }

    println!("\nSnapshots:");
    match v.snapshots(name) {
        Ok(s) if s.is_empty() => println!("  none"),
        Ok(s) => s.iter().for_each(|n| println!("  {n}")),
        Err(e) => println!("  error: {e}"),
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn good_names() {
        for n in ["ubuntu26.04", "kali-pentest", "win11_x", "a", "v+1"] {
            assert!(validate_name(n).is_ok(), "{n}");
        }
    }

    #[test]
    fn bad_names() {
        let long = "a".repeat(65);
        for n in [
            "",
            "-x",
            ".x",
            "a b",
            "a/b",
            "a'b",
            "a;rm",
            "ä",
            long.as_str(),
        ] {
            assert!(validate_name(n).is_err(), "{n:?}");
        }
    }

    #[test]
    fn gib_format() {
        assert_eq!(gib(6291456 * 1024), "6.0 GiB");
        assert_eq!(gib(0), "0.0 GiB");
    }
}
