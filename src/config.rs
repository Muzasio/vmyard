//! Optional user settings: `~/.config/vmyard/config.toml`.
//!
//! Order: command-line flag > config file > built-in default.
//! A missing file is fine (built-in defaults). A broken file stops vmyard
//! with a clear message, so a typo never silently changes where backups go.

use crate::{Uri, sys};
use serde::Deserialize;
use std::env;
use std::path::{Path, PathBuf};

const FILE: &str = "config.toml";

/// Written by `vmyard config init`. Every line is the built-in default.
pub const EXAMPLE: &str = r#"# vmyard settings. Command-line flags win over these.
# Delete a line to use the built-in default.

# libvirt connection: "system" (needs libvirt group) or "session" (per user)
uri = "system"

# Where backups go. Absolute path, or start with "~/".
backup_dir = "~/vmyard-backups"

# Compress backup disks with zstd (turn off for one run with --no-zstd)
backup_zstd = false

# Storage pool for restore and image list/import
pool = "default"

# Seconds `stop` waits for "shut off" (0 = do not wait)
stop_wait = 60

# Seconds ssh/run/copy-in/copy-out wait for IP and SSH (0 = no wait)
guest_wait = 60
"#;

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct Raw {
    uri: Option<String>,
    backup_dir: Option<String>,
    backup_zstd: Option<bool>,
    pool: Option<String>,
    stop_wait: Option<u64>,
    guest_wait: Option<u64>,
}

/// Settings after the file is read and checked.
#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    pub uri: Uri,
    /// None = built-in `~/vmyard-backups`.
    pub backup_dir: Option<PathBuf>,
    pub backup_zstd: bool,
    pub pool: String,
    pub stop_wait: u64,
    pub guest_wait: u64,
    /// The file these came from, if one was read.
    pub source: Option<PathBuf>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            uri: Uri::System,
            backup_dir: None,
            backup_zstd: false,
            pool: "default".into(),
            stop_wait: 60,
            guest_wait: 60,
            source: None,
        }
    }
}

/// Longest wait allowed in the file (1 hour).
const MAX_WAIT: u64 = 3600;

/// Config file path. Does not create anything.
pub fn path() -> Result<PathBuf, String> {
    let base = match env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        Some(v) => PathBuf::from(v),
        None => PathBuf::from(env::var_os("HOME").ok_or("HOME is not set")?).join(".config"),
    };
    if !base.is_absolute() {
        return Err("XDG_CONFIG_HOME must be an absolute path".into());
    }
    Ok(base.join("vmyard").join(FILE))
}

/// Read the config file if it exists.
pub fn load() -> Result<Config, String> {
    let p = path()?;
    let meta = match std::fs::symlink_metadata(&p) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Config::default()),
        Err(e) => return Err(format!("{}: {e}", p.display())),
    };
    check_file(&p, &meta)?;
    let text = std::fs::read_to_string(&p).map_err(|e| format!("{}: {e}", p.display()))?;
    let mut c = parse(&text, &sys::home()?).map_err(|e| format!("{}: {e}", p.display()))?;
    c.source = Some(p);
    Ok(c)
}

/// Only a plain file, owned by the user who owns $HOME, that nobody else can write.
fn check_file(p: &Path, meta: &std::fs::Metadata) -> Result<(), String> {
    use std::os::unix::fs::MetadataExt;
    if !meta.file_type().is_file() {
        return Err(format!(
            "{} must be a plain file (not a link or folder)",
            p.display()
        ));
    }
    let home = std::fs::metadata(sys::home()?).map_err(|e| format!("HOME: {e}"))?;
    if meta.uid() != home.uid() {
        return Err(format!("{} is not owned by you", p.display()));
    }
    if meta.mode() & 0o022 != 0 {
        return Err(format!(
            "{} can be changed by other users; fix: chmod 600 {}",
            p.display(),
            p.display()
        ));
    }
    Ok(())
}

/// Parse and check config text. `home` expands a leading "~/".
pub fn parse(text: &str, home: &Path) -> Result<Config, String> {
    let raw: Raw = toml::from_str(text).map_err(|e| e.to_string())?;
    let mut c = Config::default();
    if let Some(u) = raw.uri {
        c.uri = match u.as_str() {
            "system" => Uri::System,
            "session" => Uri::Session,
            _ => {
                return Err(format!(
                    "uri must be \"system\" or \"session\", not \"{u}\""
                ));
            }
        };
    }
    if let Some(d) = raw.backup_dir {
        c.backup_dir = Some(expand_dir(&d, home)?);
    }
    if let Some(z) = raw.backup_zstd {
        c.backup_zstd = z;
    }
    if let Some(p) = raw.pool {
        if !valid_pool(&p) {
            return Err(format!(
                "pool \"{p}\": use letters, digits, '-', '_', '.' (max 64, not starting with '-' or '.')"
            ));
        }
        c.pool = p;
    }
    if let Some(w) = raw.stop_wait {
        c.stop_wait = check_wait("stop_wait", w)?;
    }
    if let Some(w) = raw.guest_wait {
        c.guest_wait = check_wait("guest_wait", w)?;
    }
    Ok(c)
}

fn check_wait(key: &str, w: u64) -> Result<u64, String> {
    if w > MAX_WAIT {
        return Err(format!("{key} must be 0..={MAX_WAIT} seconds, not {w}"));
    }
    Ok(w)
}

/// "~/x" or "/abs/x"; no "..", no control characters.
fn expand_dir(d: &str, home: &Path) -> Result<PathBuf, String> {
    if d.chars().any(char::is_control) {
        return Err("backup_dir has control characters".into());
    }
    let p = if let Some(rest) = d.strip_prefix("~/") {
        home.join(rest)
    } else if d.starts_with('/') {
        PathBuf::from(d)
    } else {
        return Err(format!(
            "backup_dir must be absolute or start with \"~/\", not \"{d}\""
        ));
    };
    if p.components().any(|c| c == std::path::Component::ParentDir) {
        return Err("backup_dir must not contain \"..\"".into());
    }
    Ok(p)
}

fn valid_pool(p: &str) -> bool {
    !p.is_empty()
        && p.len() <= 64
        && !p.starts_with(['-', '.'])
        && p.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// `vmyard config show`: values in use and where they came from.
pub fn cmd_show(c: &Config) -> i32 {
    match &c.source {
        Some(p) => println!("File: {}", p.display()),
        None => match path() {
            Ok(p) => println!("File: {} (not there: built-in defaults)", p.display()),
            Err(e) => println!("File: none ({e})"),
        },
    }
    let dir = match &c.backup_dir {
        Some(d) => d.display().to_string(),
        None => "~/vmyard-backups".into(),
    };
    println!(
        "uri         = {}",
        if c.uri == Uri::System {
            "system"
        } else {
            "session"
        }
    );
    println!("backup_dir  = {dir}");
    println!("backup_zstd = {}", c.backup_zstd);
    println!("pool        = {}", c.pool);
    println!("stop_wait   = {}", c.stop_wait);
    println!("guest_wait  = {}", c.guest_wait);
    0
}

/// `vmyard config init`: write the example file (never overwrites).
pub fn cmd_init() -> i32 {
    let p = match sys::config_dir() {
        Ok(d) => d.join(FILE),
        Err(e) => {
            eprintln!("error: {e}");
            return 1;
        }
    };
    if p.exists() {
        println!("{} already exists (not changed)", p.display());
        return 0;
    }
    match sys::write_private_file(&p, EXAMPLE.as_bytes()) {
        Ok(()) => {
            println!("Wrote {}", p.display());
            0
        }
        Err(e) => {
            eprintln!("error: {e}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h() -> PathBuf {
        PathBuf::from("/h")
    }

    #[test]
    fn example_equals_defaults() {
        let c = parse(EXAMPLE, &h()).unwrap();
        let d = Config {
            backup_dir: Some(PathBuf::from("/h/vmyard-backups")),
            ..Config::default()
        };
        assert_eq!(c, d);
    }

    #[test]
    fn empty_file_is_defaults() {
        assert_eq!(parse("", &h()).unwrap(), Config::default());
    }

    #[test]
    fn values_are_read() {
        let c = parse(
            "uri = \"session\"\nbackup_dir = \"/mnt/b\"\nbackup_zstd = true\npool = \"fast\"\nstop_wait = 5\nguest_wait = 0\n",
            &h(),
        )
        .unwrap();
        assert_eq!(c.uri, Uri::Session);
        assert_eq!(c.backup_dir, Some(PathBuf::from("/mnt/b")));
        assert!(c.backup_zstd);
        assert_eq!(c.pool, "fast");
        assert_eq!((c.stop_wait, c.guest_wait), (5, 0));
    }

    #[test]
    fn bad_values_refused() {
        for bad in [
            "uri = \"qemu+ssh://x/system\"",
            "backup_dir = \"rel/dir\"",
            "backup_dir = \"~/a/../../etc\"",
            "backup_dir = \"/a\\nb\"",
            "pool = \"-x\"",
            "pool = \"a b\"",
            "pool = \"a/b\"",
            "stop_wait = 99999",
            "unknown_key = 1",
            "stop_wait = -1",
        ] {
            assert!(parse(bad, &h()).is_err(), "accepted: {bad}");
        }
    }
}
