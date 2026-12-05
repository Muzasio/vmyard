//! Phase 6: guest access over SSH with vmyard's own key
//! (`~/.config/vmyard/ssh/`, never `~/.ssh`).
//!
//! Each VM gets its own known_hosts file and host key alias, so a new VM
//! on an old IP never trips "host key changed".

use crate::preset::check_user;
use crate::sys;
use crate::virsh::Virsh;
use crate::vm::validate_name;
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Where a VM can be reached.
pub struct Target {
    pub user: String,
    pub ip: Ipv4Addr,
    key: PathBuf,
    known_hosts: PathBuf,
    vm: String,
}

fn ssh_dir() -> Result<PathBuf, String> {
    Ok(sys::config_dir()?.join("ssh"))
}

/// known_hosts file of one VM (removed when the VM is deleted).
pub fn known_hosts_file(vm: &str) -> Result<PathBuf, String> {
    let d = ssh_dir()?.join("known_hosts.d");
    sys::make_private_dir(&d)?;
    Ok(d.join(vm))
}

/// First IPv4 address in a `domifaddr` address list ("192.0.2.5/24").
pub fn first_ipv4(addrs: &[String]) -> Option<Ipv4Addr> {
    addrs
        .iter()
        .filter_map(|a| a.split('/').next())
        .find_map(|a| a.parse().ok())
}

/// Wait up to `wait` seconds for an IPv4 lease (and, if `ssh_port`, for
/// port 22 to answer).
pub fn wait_ip(v: &Virsh, vm: &str, wait: u64, ssh_port: bool) -> Result<Ipv4Addr, String> {
    let end = Instant::now() + Duration::from_secs(wait);
    loop {
        let state = v.state(vm)?;
        if state != "running" {
            return Err(format!("{vm} is {state} (start it: vmyard start {vm})"));
        }
        let ip = first_ipv4(&v.addresses(vm).unwrap_or_default());
        if let Some(ip) = ip {
            let addr = SocketAddr::from((ip, 22));
            if !ssh_port || TcpStream::connect_timeout(&addr, Duration::from_secs(2)).is_ok() {
                return Ok(ip);
            }
        }
        if Instant::now() >= end {
            return Err(match ip {
                None => format!("{vm} has no IP yet (try --wait 120)"),
                Some(ip) => format!("{vm} ({ip}) does not answer on port 22 yet (try --wait 120)"),
            });
        }
        std::thread::sleep(Duration::from_secs(2));
    }
}

/// User from `--user`, else the one vmyard stored at create time.
fn user_for(v: &Virsh, vm: &str, user: Option<&str>) -> Result<String, String> {
    let u = match user {
        Some(u) => u.to_string(),
        None => v.guest_user(vm).ok_or_else(|| {
            format!(
                "no guest user stored for {vm}: pass --user NAME, \
                 or store it with: vmyard edit {vm} --guest-user NAME"
            )
        })?,
    };
    check_user(&u)?;
    Ok(u)
}

pub fn target(v: &Virsh, vm: &str, user: Option<&str>, wait: u64) -> Result<Target, String> {
    validate_name(vm)?;
    if !v.exists(vm) {
        return Err(format!("no VM named {vm:?}"));
    }
    let user = user_for(v, vm, user)?;
    let key = ssh_dir()?.join("id_ed25519");
    if !key.is_file() {
        return Err(format!(
            "no vmyard SSH key at {} (it is made by vmyard create)",
            key.display()
        ));
    }
    let ip = wait_ip(v, vm, wait, wait > 0)?;
    Ok(Target {
        user,
        ip,
        key,
        known_hosts: known_hosts_file(vm)?,
        vm: vm.to_string(),
    })
}

impl Target {
    /// Options shared by ssh and scp. `batch`: never ask for a password.
    pub fn opts(&self, batch: bool) -> Result<Vec<String>, String> {
        let mut o = vec!["-i".to_string(), sys::path_str(&self.key)?.to_string()];
        for kv in [
            "IdentitiesOnly=yes".to_string(),
            format!("UserKnownHostsFile={}", sys::path_str(&self.known_hosts)?),
            "StrictHostKeyChecking=accept-new".to_string(),
            format!("HostKeyAlias=vmyard-{}", self.vm),
            "ConnectTimeout=10".to_string(),
            "LogLevel=ERROR".to_string(),
        ] {
            o.push("-o".into());
            o.push(kv);
        }
        if batch {
            o.push("-o".into());
            o.push("BatchMode=yes".into());
        }
        Ok(o)
    }

    pub fn login(&self) -> String {
        format!("{}@{}", self.user, self.ip)
    }
}

/// Remote path: plain text, one line.
fn check_remote(p: &str) -> Result<(), String> {
    if p.is_empty() || p.len() > 4096 || p.chars().any(char::is_control) {
        Err(format!("remote path {p:?}: one line, 1-4096 chars"))
    } else {
        Ok(())
    }
}

fn code(r: Result<i32, String>) -> i32 {
    r.unwrap_or_else(|e| {
        eprintln!("error: {e}");
        1
    })
}

pub fn ip(v: &Virsh, vm: &str, wait: u64) -> i32 {
    code((|| {
        validate_name(vm)?;
        if !v.exists(vm) {
            return Err(format!("no VM named {vm:?}"));
        }
        println!("{}", wait_ip(v, vm, wait, false)?);
        Ok(0)
    })())
}

/// Interactive login shell.
pub fn ssh(v: &Virsh, vm: &str, user: Option<&str>, wait: u64) -> i32 {
    code((|| {
        let t = target(v, vm, user, wait)?;
        let mut args = t.opts(false)?;
        args.push(t.login());
        let a: Vec<&str> = args.iter().map(String::as_str).collect();
        sys::run_code("ssh", &a)
    })())
}

/// POSIX shell single-quote one word: `it's` -> `'it'\''s'`.
pub fn sh_quote(w: &str) -> String {
    format!("'{}'", w.replace('\'', r"'\''"))
}

/// Run one command in the guest; returns its exit code (255 = SSH failed).
/// ssh joins words with spaces for the guest shell, so each word is quoted:
/// the guest gets exactly the words given. Shell features: `-- sh -c '...'`.
pub fn run(v: &Virsh, vm: &str, user: Option<&str>, wait: u64, cmd: &[String]) -> i32 {
    code((|| {
        if cmd.is_empty() {
            return Err("give a command after --, e.g. vmyard run box -- uname -a".into());
        }
        let t = target(v, vm, user, wait)?;
        let mut args = t.opts(true)?;
        args.push(t.login());
        args.push("--".into());
        let line: Vec<String> = cmd.iter().map(|w| sh_quote(w)).collect();
        args.push(line.join(" "));
        let a: Vec<&str> = args.iter().map(String::as_str).collect();
        sys::run_code("ssh", &a)
    })())
}

fn scp(t: &Target, from: &str, to: &str) -> Result<i32, String> {
    let mut args = t.opts(true)?;
    args.extend([
        "-r".into(),
        "-p".into(),
        "--".into(),
        from.into(),
        to.into(),
    ]);
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    sys::run_code("scp", &a)
}

/// Copy a local file or folder into the guest.
pub fn copy_in(
    v: &Virsh,
    vm: &str,
    user: Option<&str>,
    wait: u64,
    local: &Path,
    remote: &str,
) -> i32 {
    code((|| {
        check_remote(remote)?;
        if !local.exists() {
            return Err(format!("{} does not exist", local.display()));
        }
        let t = target(v, vm, user, wait)?;
        let to = format!("{}:{remote}", t.login());
        scp(&t, sys::path_str(local)?, &to)
    })())
}

/// Copy a file or folder from the guest to this PC.
pub fn copy_out(
    v: &Virsh,
    vm: &str,
    user: Option<&str>,
    wait: u64,
    remote: &str,
    local: &Path,
) -> i32 {
    code((|| {
        check_remote(remote)?;
        let t = target(v, vm, user, wait)?;
        let from = format!("{}:{remote}", t.login());
        scp(&t, &from, sys::path_str(local)?)
    })())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ipv4_pick() {
        let a = vec!["fe80::1/64".to_string(), "192.0.2.7/24".to_string()];
        assert_eq!(first_ipv4(&a), Some(Ipv4Addr::new(192, 0, 2, 7)));
        assert_eq!(first_ipv4(&[]), None);
        assert_eq!(first_ipv4(&["junk".to_string()]), None);
    }

    #[test]
    fn quoting() {
        assert_eq!(sh_quote("exit 7"), "'exit 7'");
        assert_eq!(sh_quote("it's"), r"'it'\''s'");
        assert_eq!(sh_quote(""), "''");
        assert_eq!(sh_quote("$(id);`x`"), "'$(id);`x`'");
    }

    #[test]
    fn remote_paths() {
        assert!(check_remote("/srv/out dir").is_ok());
        assert!(check_remote("").is_err());
        assert!(check_remote("a\nb").is_err());
    }
}
