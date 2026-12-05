//! Phase 5: VM presets, stored as TOML in ~/.config/vmyard/presets/ (700/600).

use crate::sys;
use crate::vm::validate_name;
use serde::Deserialize;
use std::path::PathBuf;

#[derive(Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Preset {
    /// One line shown by `preset list`.
    #[serde(default)]
    pub description: String,
    /// Base image volume in `pool` (put there with `vmyard image import`).
    pub image: String,
    #[serde(default = "default_pool")]
    pub pool: String,
    /// virt-install --os-variant, e.g. "archlinux".
    pub os_variant: String,
    pub vcpus: u32,
    pub memory_mib: u32,
    pub disk_gib: u32,
    #[serde(default = "default_net")]
    pub network: String,
    /// User made by cloud-init (sudo without password, SSH key only).
    pub user: String,
    /// "auto" = vmyard's own key in ~/.config/vmyard/ssh/, or a path to a .pub file.
    #[serde(default = "default_key")]
    pub ssh_key: String,
}

fn default_pool() -> String {
    "default".into()
}
fn default_net() -> String {
    "default".into()
}
fn default_key() -> String {
    "auto".into()
}

/// Example written by `vmyard preset init`. No personal data.
pub const EXAMPLE_NAME: &str = "arch-cloud";
pub const EXAMPLE: &str = r#"# vmyard preset: Arch Linux cloud image, SSH login only.
# Get the image: https://geo.mirror.pkgbuild.com/images/latest/
# then: vmyard image import Arch-Linux-x86_64-cloudimg.qcow2 --name arch-cloud.qcow2
description = "Arch Linux cloud image, 2 CPU, 4 GiB, 20 GiB disk"
image = "arch-cloud.qcow2"
pool = "default"
os_variant = "archlinux"
vcpus = 2
memory_mib = 4096
disk_gib = 20
network = "default"
user = "tester"
ssh_key = "auto"
"#;

/// Simple word: letters, digits, `.`, `_`, `-`; 1-64 chars; no leading `-`/`.`.
pub fn word(field: &str, v: &str) -> Result<(), String> {
    let ok = !v.is_empty()
        && v.len() <= 64
        && !v.starts_with('-')
        && !v.starts_with('.')
        && v.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if ok {
        Ok(())
    } else {
        Err(format!("{field} {v:?}: use 1-64 of A-Z a-z 0-9 . _ -"))
    }
}

/// Guest login user: lowercase, starts with a letter, max 32, not root.
pub fn check_user(user: &str) -> Result<(), String> {
    let ok = !user.is_empty()
        && user.len() <= 32
        && user.starts_with(|c: char| c.is_ascii_lowercase())
        && user
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-');
    if !ok || user == "root" {
        return Err(format!(
            "user {user:?}: lowercase, start with a letter, max 32, not root"
        ));
    }
    Ok(())
}

impl Preset {
    pub fn validate(&self) -> Result<(), String> {
        word("image", &self.image)?;
        word("pool", &self.pool)?;
        word("os_variant", &self.os_variant)?;
        word("network", &self.network)?;
        check_user(&self.user)?;
        if !(1..=64).contains(&self.vcpus) {
            return Err("vcpus: 1-64".into());
        }
        if !(256..=262144).contains(&self.memory_mib) {
            return Err("memory_mib: 256-262144".into());
        }
        if !(1..=4096).contains(&self.disk_gib) {
            return Err("disk_gib: 1-4096".into());
        }
        if self.description.chars().any(char::is_control) || self.description.len() > 200 {
            return Err("description: max 200 chars, one line".into());
        }
        Ok(())
    }
}

pub fn parse(text: &str) -> Result<Preset, String> {
    let p: Preset = toml::from_str(text).map_err(|e| format!("bad preset: {e}"))?;
    p.validate()?;
    Ok(p)
}

fn dir() -> Result<PathBuf, String> {
    let d = sys::config_dir()?.join("presets");
    sys::make_private_dir(&d)?;
    Ok(d)
}

pub fn load(name: &str) -> Result<Preset, String> {
    validate_name(name).map_err(|e| format!("preset: {e}"))?;
    let path = dir()?.join(format!("{name}.toml"));
    let text = std::fs::read_to_string(&path)
        .map_err(|e| format!("cannot read preset {name:?} ({}): {e}", path.display()))?;
    parse(&text).map_err(|e| format!("{}: {e}", path.display()))
}

/// All presets by name (sorted), loaded.
/// A preset name and its loaded content (or the load error).
pub type Named = (String, Result<Preset, String>);

pub fn all() -> Result<Vec<Named>, String> {
    let d = dir()?;
    let mut names: Vec<String> = std::fs::read_dir(&d)
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .filter_map(|e| {
                    e.file_name()
                        .to_str()?
                        .strip_suffix(".toml")
                        .map(String::from)
                })
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    Ok(names
        .into_iter()
        .map(|n| {
            let p = load(&n);
            (n, p)
        })
        .collect())
}

pub fn cmd_list() -> i32 {
    let list = match all() {
        Ok(l) => l,
        Err(e) => {
            eprintln!("error: {e}");
            return 1;
        }
    };
    if list.is_empty() {
        let d = dir().map(|d| d.display().to_string()).unwrap_or_default();
        println!("No presets in {d}. Make an example: vmyard preset init");
        return 0;
    }
    for (n, p) in list {
        match p {
            Ok(p) => println!("{n:<20} {}", p.description),
            Err(e) => println!("{n:<20} (error: {e})"),
        }
    }
    0
}

pub fn cmd_init() -> i32 {
    let path = match dir() {
        Ok(d) => d.join(format!("{EXAMPLE_NAME}.toml")),
        Err(e) => {
            eprintln!("error: {e}");
            return 1;
        }
    };
    if path.exists() {
        println!("{} already exists (not changed)", path.display());
        return 0;
    }
    match sys::write_private_file(&path, EXAMPLE.as_bytes()) {
        Ok(()) => {
            println!("Wrote {}", path.display());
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

    #[test]
    fn example_is_valid() {
        let p = parse(EXAMPLE).unwrap();
        assert_eq!(p.image, "arch-cloud.qcow2");
        assert_eq!(p.vcpus, 2);
        assert_eq!(p.ssh_key, "auto");
    }

    #[test]
    fn defaults_filled() {
        let p = parse(
            "image='a.qcow2'\nos_variant='archlinux'\nvcpus=1\nmemory_mib=512\ndisk_gib=5\nuser='t'\n",
        )
        .unwrap();
        assert_eq!(p.pool, "default");
        assert_eq!(p.network, "default");
        assert_eq!(p.ssh_key, "auto");
    }

    #[test]
    fn rejects_bad_values() {
        let base = EXAMPLE.to_string();
        for (from, to) in [
            ("vcpus = 2", "vcpus = 0"),
            ("memory_mib = 4096", "memory_mib = 10"),
            ("disk_gib = 20", "disk_gib = 0"),
            ("user = \"tester\"", "user = \"root\""),
            ("user = \"tester\"", "user = \"Bad User\""),
            ("image = \"arch-cloud.qcow2\"", "image = \"../x,y\""),
            ("network = \"default\"", "network = \"-x\""),
            ("pool = \"default\"", "pool = \"a b\""),
        ] {
            let t = base.replace(from, to);
            assert_ne!(t, base, "{from}");
            assert!(parse(&t).is_err(), "{to}");
        }
    }

    #[test]
    fn rejects_unknown_field() {
        assert!(parse(&format!("{EXAMPLE}\nextra = 1\n")).is_err());
    }
}
