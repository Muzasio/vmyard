//! Small helpers for running external programs safely.
//! No shell: every call is a program name plus fixed arguments.

use std::env;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

/// Result of a finished program.
pub struct Ran {
    pub ok: bool,
    pub stdout: String,
    pub stderr: String,
}

/// Find a program in PATH. Returns its full path.
pub fn find_in_path(name: &str) -> Option<PathBuf> {
    let paths = env::var_os("PATH")?;
    env::split_paths(&paths)
        .map(|dir| dir.join(name))
        .find(|p| is_executable(p))
}

fn is_executable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    p.metadata()
        .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

/// Run a program with fixed args. Kills it after `timeout`.
pub fn run(prog: &str, args: &[&str], timeout: Duration) -> Result<Ran, String> {
    let path = find_in_path(prog).ok_or_else(|| format!("{prog} not found in PATH"))?;
    let mut child = Command::new(path)
        .args(args)
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot start {prog}: {e}"))?;

    // Read output in threads so a big output cannot block the program.
    let out_t = reader(child.stdout.take());
    let err_t = reader(child.stderr.take());

    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if start.elapsed() >= timeout => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{prog} timed out after {}s", timeout.as_secs()));
            }
            Ok(None) => thread::sleep(Duration::from_millis(50)),
            Err(e) => return Err(format!("{prog}: {e}")),
        }
    };

    let stdout = out_t.join().unwrap_or_default();
    let stderr = err_t.join().unwrap_or_default();
    Ok(Ran {
        ok: status.success(),
        stdout,
        stderr,
    })
}

/// Run a program attached to this terminal (for consoles). No timeout.
pub fn run_interactive(prog: &str, args: &[&str]) -> Result<bool, String> {
    let path = find_in_path(prog).ok_or_else(|| format!("{prog} not found in PATH"))?;
    let status = Command::new(path)
        .args(args)
        .status()
        .map_err(|e| format!("cannot start {prog}: {e}"))?;
    Ok(status.success())
}

/// Like `run_interactive`, but returns the program's exit code
/// (for `vmyard run`, so scripts see the guest command's result).
pub fn run_code(prog: &str, args: &[&str]) -> Result<i32, String> {
    let path = find_in_path(prog).ok_or_else(|| format!("{prog} not found in PATH"))?;
    let status = Command::new(path)
        .args(args)
        .status()
        .map_err(|e| format!("cannot start {prog}: {e}"))?;
    Ok(status.code().unwrap_or(1))
}

/// Run a long program (copies, uploads) with output to this terminal.
pub fn run_long(prog: &str, args: &[&str]) -> Result<(), String> {
    match run_code(prog, args)? {
        0 => Ok(()),
        c => Err(format!("{prog} failed (exit {c})")),
    }
}

/// `$HOME` as a path.
pub fn home() -> Result<PathBuf, String> {
    let h = env::var_os("HOME").ok_or("HOME is not set")?;
    let p = PathBuf::from(h);
    if p.is_absolute() {
        Ok(p)
    } else {
        Err("HOME must be an absolute path".into())
    }
}

/// Current UTC time as ("20261205-143000", "2026-12-05T14:30:00Z").
pub fn utc_now() -> (String, String) {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    utc_parts(secs)
}

pub fn utc_parts(secs: i64) -> (String, String) {
    let (days, rem) = (secs.div_euclid(86400), secs.rem_euclid(86400));
    let (y, m, d) = civil_from_days(days);
    let (hh, mm, ss) = (rem / 3600, rem % 3600 / 60, rem % 60);
    (
        format!("{y:04}{m:02}{d:02}-{hh:02}{mm:02}{ss:02}"),
        format!("{y:04}-{m:02}-{d:02}T{hh:02}:{mm:02}:{ss:02}Z"),
    )
}

/// Days since 1970-01-01 to (year, month, day). H. Hinnant's algorithm.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d)
}

/// sha256 of a file as lowercase hex. Reads in 1 MiB blocks.
pub fn sha256_file(path: &Path) -> Result<String, String> {
    use sha2::{Digest, Sha256};
    let mut f = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f
            .read(&mut buf)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// A new private (700) temp dir under the vmyard cache; removed on drop.
pub struct TempDir(pub PathBuf);

impl TempDir {
    pub fn new(tag: &str) -> Result<Self, String> {
        let p = cache_dir()?.join(format!("{tag}-{}", std::process::id()));
        if p.exists() {
            std::fs::remove_dir_all(&p).map_err(|e| format!("{}: {e}", p.display()))?;
        }
        make_private_dir(&p)?;
        Ok(Self(p))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Path as UTF-8 text (virsh args are strings).
pub fn path_str(p: &Path) -> Result<&str, String> {
    p.to_str()
        .ok_or_else(|| format!("path is not UTF-8: {}", p.display()))
}

/// Ask "type yes". `assume_yes` skips the question (the --yes flag).
pub fn confirm(question: &str, assume_yes: bool) -> bool {
    if assume_yes {
        return true;
    }
    use std::io::{BufRead, Write};
    print!("{question} Type yes to go on: ");
    let _ = std::io::stdout().flush();
    let mut line = String::new();
    if std::io::stdin().lock().read_line(&mut line).is_err() {
        return false;
    }
    line.trim() == "yes"
}

/// `$XDG_CONFIG_HOME/vmyard` or `~/.config/vmyard`, created with mode 700.
pub fn config_dir() -> Result<PathBuf, String> {
    private_dir("XDG_CONFIG_HOME", ".config")
}

/// `$XDG_CACHE_HOME/vmyard` or `~/.cache/vmyard`, created with mode 700.
pub fn cache_dir() -> Result<PathBuf, String> {
    private_dir("XDG_CACHE_HOME", ".cache")
}

fn private_dir(var: &str, fallback: &str) -> Result<PathBuf, String> {
    let base = match env::var_os(var).filter(|v| !v.is_empty()) {
        Some(v) => PathBuf::from(v),
        None => {
            let home = env::var_os("HOME").ok_or("HOME is not set")?;
            PathBuf::from(home).join(fallback)
        }
    };
    if !base.is_absolute() {
        return Err(format!("{var} must be an absolute path"));
    }
    let dir = base.join("vmyard");
    make_private_dir(&dir)?;
    Ok(dir)
}

/// Create a dir (and parents) and set it to mode 700.
pub fn make_private_dir(dir: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
        .map_err(|e| format!("cannot chmod {}: {e}", dir.display()))
}

/// Write a new file with mode 600 (fails if it already exists).
pub fn write_private_file(path: &Path, data: &[u8]) -> Result<(), String> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .map_err(|e| format!("cannot create {}: {e}", path.display()))?;
    f.write_all(data)
        .map_err(|e| format!("cannot write {}: {e}", path.display()))
}

fn reader<R: Read + Send + 'static>(src: Option<R>) -> thread::JoinHandle<String> {
    thread::spawn(move || {
        let mut buf = String::new();
        if let Some(mut r) = src {
            let _ = r.read_to_string(&mut buf);
        }
        buf
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn big_output_does_not_block() {
        // ~1 MB output, more than a pipe buffer.
        let r = run(
            "head",
            &["-c", "1000000", "/dev/zero"],
            Duration::from_secs(10),
        )
        .unwrap();
        assert!(r.ok);
        assert_eq!(r.stdout.len(), 1_000_000);
    }

    #[test]
    fn timeout_kills() {
        let e = run("sleep", &["5"], Duration::from_millis(300))
            .err()
            .unwrap();
        assert!(e.contains("timed out"));
    }

    #[test]
    fn utc_dates() {
        assert_eq!(utc_parts(0).1, "1970-01-01T00:00:00Z");
        // 2024-02-29 12:34:56 UTC (leap day)
        assert_eq!(utc_parts(1_709_210_096).0, "20240229-123456");
        assert_eq!(utc_parts(1_798_761_600).1, "2027-01-01T00:00:00Z");
    }

    #[test]
    fn sha256_known() {
        let d = std::env::temp_dir().join(format!("vmyard-sha-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let f = d.join("abc");
        std::fs::write(&f, b"abc").unwrap();
        assert_eq!(
            sha256_file(&f).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn missing_program() {
        assert!(run("no-such-prog-xyz", &[], Duration::from_secs(1)).is_err());
    }
}
