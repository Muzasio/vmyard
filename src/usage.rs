//! Who uses which disk image: VMs (any disk or CD) and qcow2 overlays
//! (backing files). Used by `delete` and `storage orphans` so a shared
//! base image is never removed by mistake.

use crate::virsh::{Src, Virsh, parse_disk_sources};
use std::collections::HashMap;

pub struct Vol {
    pub pool: String,
    pub name: String,
    pub path: String,
    /// libvirt volume type: file, dir, block, ...
    pub kind: String,
    pub format: String,
    pub capacity: u64,
    pub allocation: u64,
    pub backing: Option<String>,
}

#[derive(Default)]
pub struct Usage {
    /// path -> VMs that use it as a disk or CD
    pub by_vm: HashMap<String, Vec<String>>,
    /// path -> volumes (paths) that use it as backing file
    pub by_overlay: HashMap<String, Vec<String>>,
    pub vols: Vec<Vol>,
}

/// Disk paths of one domain (file and pool volumes; CDs included).
pub fn domain_paths(v: &Virsh, xml: &str) -> Result<Vec<(String, String, String)>, String> {
    let mut out = Vec::new();
    for d in parse_disk_sources(xml)? {
        let path = match d.src {
            Src::File(p) => p,
            Src::Volume { pool, vol } => match v.vol_path(&pool, &vol) {
                Ok(p) => p,
                Err(_) => continue,
            },
            _ => continue,
        };
        out.push((d.target, d.device, path));
    }
    Ok(out)
}

pub fn scan(v: &Virsh) -> Result<Usage, String> {
    let mut u = Usage::default();
    for vm in v.list_names()? {
        let xml = v.dumpxml(&vm)?;
        for (_, _, path) in domain_paths(v, &xml)? {
            u.by_vm.entry(path).or_default().push(vm.clone());
        }
    }
    for pool in v.active_pools()? {
        for (name, path) in v.vol_list(&pool)? {
            let Ok(x) = v.vol_xml(&path) else { continue };
            if let Some(b) = &x.backing {
                u.by_overlay
                    .entry(b.clone())
                    .or_default()
                    .push(path.clone());
            }
            u.vols.push(Vol {
                pool: pool.clone(),
                name,
                path,
                kind: x.kind,
                format: x.format,
                capacity: x.capacity,
                allocation: x.allocation,
                backing: x.backing,
            });
        }
    }
    Ok(u)
}

impl Usage {
    /// Why `path` must be kept when `vm` is deleted, or None if it is free.
    pub fn keep_reason(&self, path: &str, vm: &str) -> Option<String> {
        if let Some(others) = self.by_vm.get(path) {
            let others: Vec<&str> = others
                .iter()
                .filter(|o| o.as_str() != vm)
                .map(String::as_str)
                .collect();
            if !others.is_empty() {
                return Some(format!("also used by VM {}", others.join(", ")));
            }
        }
        if let Some(over) = self.by_overlay.get(path) {
            return Some(format!("base image of {}", over.join(", ")));
        }
        None
    }

    pub fn in_pool(&self, path: &str) -> bool {
        self.vols.iter().any(|v| v.path == path)
    }

    /// Disk images no VM and no overlay uses (folders and other files skipped).
    pub fn orphans(&self) -> Vec<&Vol> {
        self.vols
            .iter()
            .filter(|v| v.is_disk_image())
            .filter(|v| !self.by_vm.contains_key(&v.path) && !self.by_overlay.contains_key(&v.path))
            .collect()
    }
}

/// File name endings vmyard treats as disk images.
const DISK_EXT: [&str; 6] = [".qcow2", ".img", ".raw", ".iso", ".vmdk", ".vdi"];

impl Vol {
    /// A plain file that is a qcow2 image or has a disk-image name ending.
    /// Folders, notes, checksums and other files in a pool folder are not.
    pub fn is_disk_image(&self) -> bool {
        let lower = self.name.to_ascii_lowercase();
        self.kind == "file"
            && (self.format == "qcow2" || DISK_EXT.iter().any(|e| lower.ends_with(e)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vol(path: &str, backing: Option<&str>) -> Vol {
        Vol {
            pool: "default".into(),
            name: path.rsplit('/').next().unwrap().into(),
            path: path.into(),
            kind: "file".into(),
            format: "qcow2".into(),
            capacity: 1,
            allocation: 1,
            backing: backing.map(String::from),
        }
    }

    fn sample() -> Usage {
        let mut u = Usage {
            vols: vec![
                vol("/p/base.qcow2", None),
                vol("/p/a.qcow2", Some("/p/base.qcow2")),
                vol("/p/shared.qcow2", None),
                vol("/p/old.qcow2", None),
            ],
            ..Default::default()
        };
        u.by_overlay
            .insert("/p/base.qcow2".into(), vec!["/p/a.qcow2".into()]);
        u.by_vm.insert("/p/a.qcow2".into(), vec!["a".into()]);
        u.by_vm
            .insert("/p/shared.qcow2".into(), vec!["a".into(), "b".into()]);
        u
    }

    #[test]
    fn keep_rules() {
        let u = sample();
        assert_eq!(u.keep_reason("/p/a.qcow2", "a"), None);
        assert!(u.keep_reason("/p/shared.qcow2", "a").unwrap().contains("b"));
        assert!(
            u.keep_reason("/p/base.qcow2", "a")
                .unwrap()
                .contains("base image")
        );
        assert!(u.in_pool("/p/old.qcow2"));
        assert!(!u.in_pool("/elsewhere/x.qcow2"));
    }

    #[test]
    fn orphan_list() {
        let u = sample();
        let o: Vec<&str> = u.orphans().iter().map(|v| v.path.as_str()).collect();
        assert_eq!(o, vec!["/p/old.qcow2"]);
    }

    #[test]
    fn only_disk_images() {
        let mut v = vol("/p/notes.txt", None);
        v.format = "raw".into();
        assert!(!v.is_disk_image());
        v.name = "win.ISO".into();
        assert!(v.is_disk_image());
        v.name = "seed".into();
        v.kind = "dir".into();
        assert!(!v.is_disk_image());
        let mut q = vol("/p/noext", None);
        assert!(q.is_disk_image()); // qcow2 by format
        q.kind = "dir".into();
        assert!(!q.is_disk_image());
    }
}
