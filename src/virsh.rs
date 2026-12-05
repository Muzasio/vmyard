//! virsh wrapper: fixed args, VM name always after `--domain`.
//! Read calls run directly; changing calls go through `act` (honours --dry-run).

use crate::Uri;
use crate::sys;
use std::collections::HashMap;
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(30);
/// Changing calls (snapshots, uploads) can take longer.
const ACT_TIMEOUT: Duration = Duration::from_secs(600);

pub struct Virsh {
    uri: Uri,
    dry_run: bool,
}

/// Fields from `virsh dominfo`.
pub struct DomInfo {
    pub uuid: String,
    pub state: String,
    pub vcpus: String,
    pub max_mem_kib: Option<u64>,
    pub autostart: String,
    pub persistent: String,
}

/// One disk of a VM (from the domain XML + domblkinfo).
pub struct Disk {
    pub target: String,
    pub device: String,
    pub source: String,
    pub capacity: Option<u64>,
    pub allocation: Option<u64>,
}

impl Virsh {
    pub fn new(uri: Uri) -> Self {
        Self {
            uri,
            dry_run: false,
        }
    }

    pub fn dry(uri: Uri, dry_run: bool) -> Self {
        Self { uri, dry_run }
    }

    pub fn uri(&self) -> Uri {
        self.uri
    }

    fn run(&self, args: &[&str], timeout: Duration) -> Result<String, String> {
        let mut full = vec!["-q", "-c", self.uri.as_str()];
        full.extend_from_slice(args);
        let r = sys::run("virsh", &full, timeout)?;
        if r.ok {
            Ok(r.stdout)
        } else {
            Err(clean_err(&r.stderr))
        }
    }

    /// Read-only call.
    fn call(&self, args: &[&str]) -> Result<String, String> {
        self.run(args, TIMEOUT)
    }

    /// Changing call. With --dry-run it only prints what it would run.
    pub fn act(&self, args: &[&str]) -> Result<String, String> {
        if self.dry_run {
            println!(
                "[dry-run] virsh -c {} {}",
                self.uri.as_str(),
                args.join(" ")
            );
            return Ok(String::new());
        }
        self.run(args, ACT_TIMEOUT)
    }

    /// True if the VM exists (dominfo works).
    pub fn exists(&self, name: &str) -> bool {
        self.call(&["dominfo", "--domain", name]).is_ok()
    }

    /// State word from `virsh domstate`, e.g. "running", "shut off", "paused".
    pub fn state(&self, name: &str) -> Result<String, String> {
        Ok(self
            .call(&["domstate", "--domain", name])?
            .trim()
            .to_string())
    }

    /// Snapshot table: (name, created, state), oldest first.
    pub fn snapshot_table(&self, name: &str) -> Result<Vec<(String, String, String)>, String> {
        let out = self.call(&["snapshot-list", "--domain", name])?;
        Ok(parse_snapshot_table(&out))
    }

    /// Full path of a storage volume.
    pub fn vol_path(&self, pool: &str, vol: &str) -> Result<String, String> {
        Ok(self
            .call(&["vol-path", "--pool", pool, "--vol", vol])?
            .trim()
            .to_string())
    }

    /// Volume names in a pool.
    pub fn vol_list(&self, pool: &str) -> Result<Vec<(String, String)>, String> {
        let out = self.call(&["vol-list", "--pool", pool])?;
        Ok(out
            .lines()
            .filter_map(|l| {
                let l = l.trim();
                let (n, p) = l.split_once(char::is_whitespace)?;
                Some((n.to_string(), p.trim().to_string()))
            })
            .collect())
    }

    /// All VM names (running and stopped), sorted.
    pub fn list_names(&self) -> Result<Vec<String>, String> {
        let out = self.call(&["list", "--all", "--name"])?;
        let mut v: Vec<String> = out
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(String::from)
            .collect();
        v.sort();
        Ok(v)
    }

    pub fn dominfo(&self, name: &str) -> Result<DomInfo, String> {
        let out = self.call(&["dominfo", "--domain", name])?;
        Ok(parse_dominfo(&out))
    }

    pub fn disks(&self, name: &str) -> Result<Vec<Disk>, String> {
        let xml = self.call(&["dumpxml", "--domain", name])?;
        let mut disks = parse_disks(&xml)?;
        // Sizes are optional: domblkinfo can fail for empty CD drives etc.
        if let Ok(out) = self.call(&["domblkinfo", "--domain", name, "--all"]) {
            let sizes = parse_blkinfo(&out);
            for d in &mut disks {
                if let Some(&(c, a)) = sizes.get(&d.target) {
                    d.capacity = Some(c);
                    d.allocation = Some(a);
                }
            }
        }
        Ok(disks)
    }

    pub fn snapshots(&self, name: &str) -> Result<Vec<String>, String> {
        let out = self.call(&["snapshot-list", "--domain", name, "--name"])?;
        Ok(out
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(String::from)
            .collect())
    }

    /// Changing call that can run for hours (disk download/upload).
    pub fn act_long(&self, args: &[&str]) -> Result<String, String> {
        if self.dry_run {
            return self.act(args);
        }
        self.run(args, LONG_TIMEOUT)
    }

    pub fn is_dry_run(&self) -> bool {
        self.dry_run
    }

    /// Saved (inactive) config XML: what backup, restore and edit work on.
    pub fn dumpxml(&self, name: &str) -> Result<String, String> {
        self.call(&["dumpxml", "--domain", name, "--inactive"])
    }

    /// Pool that holds a volume path (fails if the path is not a volume).
    pub fn vol_pool(&self, path: &str) -> Result<String, String> {
        Ok(self.call(&["vol-pool", "--vol", path])?.trim().to_string())
    }

    pub fn vol_xml(&self, path: &str) -> Result<VolXml, String> {
        parse_vol_xml(&self.call(&["vol-dumpxml", "--vol", path])?)
    }

    pub fn vol_exists(&self, path: &str) -> bool {
        self.call(&["vol-info", "--vol", path]).is_ok()
    }

    /// All pool names (active and inactive), sorted.
    pub fn pool_names(&self) -> Result<Vec<String>, String> {
        Ok(lines(&self.call(&["pool-list", "--all", "--name"])?))
    }

    /// Only active pools: volumes of inactive pools cannot be listed.
    pub fn active_pools(&self) -> Result<Vec<String>, String> {
        Ok(lines(&self.call(&["pool-list", "--name"])?))
    }

    /// Folder of a directory pool (`<target><path>`).
    pub fn pool_dir(&self, pool: &str) -> Result<String, String> {
        let xml = self.call(&["pool-dumpxml", "--pool", pool])?;
        let doc = roxmltree::Document::parse(&xml).map_err(|e| format!("pool XML: {e}"))?;
        doc.descendants()
            .find(|n| n.has_tag_name("target"))
            .and_then(|t| t.children().find(|n| n.has_tag_name("path")))
            .and_then(|p| p.text())
            .map(|s| s.trim().to_string())
            .ok_or_else(|| format!("pool {pool} has no target path"))
    }

    /// Network names (active and inactive), sorted.
    pub fn net_names(&self) -> Result<Vec<String>, String> {
        Ok(lines(&self.call(&["net-list", "--all", "--name"])?))
    }

    pub fn net_active(&self, net: &str) -> bool {
        self.call(&["net-info", "--network", net])
            .map(|o| kv(&o).get("Active").copied() == Some("yes"))
            .unwrap_or(false)
    }

    /// Linux bridge of a network (e.g. "virbr0"), checked to be a plain
    /// interface name.
    pub fn net_bridge(&self, net: &str) -> Result<String, String> {
        let out = self.call(&["net-info", "--network", net])?;
        let br = kv(&out)
            .get("Bridge")
            .copied()
            .ok_or_else(|| format!("network {net} has no bridge"))?
            .to_string();
        if !valid_ifname(&br) {
            return Err(format!("network {net}: odd bridge name {br:?}"));
        }
        Ok(br)
    }

    /// Raw table output, passed through to the user.
    pub fn table(&self, args: &[&str]) -> Result<String, String> {
        self.call(args)
    }

    /// vmyard's own metadata block: `<guest user='...'/>`.
    pub fn guest_user(&self, name: &str) -> Option<String> {
        let out = self
            .call(&["metadata", "--domain", name, "--uri", META_URI, "--config"])
            .ok()?;
        let doc = roxmltree::Document::parse(out.trim()).ok()?;
        doc.root_element().attribute("user").map(String::from)
    }

    /// Store the guest login user. `user` must already be validated.
    pub fn set_guest_user(&self, name: &str, user: &str) -> Result<(), String> {
        let xml = format!("<guest user='{user}'/>");
        self.act(&[
            "metadata", "--domain", name, "--uri", META_URI, "--key", "vmyard", "--set", &xml,
            "--config",
        ])
        .map(|_| ())
    }

    /// IP addresses of a running VM.
    /// system: DHCP lease of its libvirt network.
    /// session: the VM sits on a system bridge (no session network), so ask
    /// the host ARP table, then the system networks' DHCP leases by MAC.
    pub fn addresses(&self, name: &str) -> Result<Vec<String>, String> {
        if self.uri == Uri::System {
            let out = self.call(&["domifaddr", "--domain", name, "--source", "lease"])?;
            return Ok(parse_ifaddr(&out));
        }
        let out = self.call(&["domifaddr", "--domain", name, "--source", "arp"])?;
        let a = parse_ifaddr(&out);
        if !a.is_empty() {
            return Ok(a);
        }
        let macs = parse_iflist_macs(&self.call(&["domiflist", "--domain", name])?);
        let sys = Virsh::new(Uri::System);
        let mut found = Vec::new();
        for net in sys.net_names().unwrap_or_default() {
            for mac in &macs {
                if let Ok(o) = sys.call(&["net-dhcp-leases", "--network", &net, "--mac", mac]) {
                    found.extend(parse_lease_ips(&o));
                }
            }
        }
        Ok(found)
    }
}

/// Namespace of vmyard's block in the domain `<metadata>`.
pub const META_URI: &str = "urn:vmyard:1";

/// Long calls: disk download/upload of big images.
const LONG_TIMEOUT: Duration = Duration::from_secs(6 * 3600);

fn lines(out: &str) -> Vec<String> {
    let mut v: Vec<String> = out
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(String::from)
        .collect();
    v.sort();
    v
}

/// Facts from `vol-dumpxml`.
pub struct VolXml {
    pub name: String,
    /// `<volume type=...>`: file, dir, block, ... (missing = file)
    pub kind: String,
    pub format: String,
    pub capacity: u64,
    pub allocation: u64,
    /// Path of the backing file (qcow2 overlays), if any.
    pub backing: Option<String>,
}

pub fn parse_vol_xml(xml: &str) -> Result<VolXml, String> {
    let doc = roxmltree::Document::parse(xml).map_err(|e| format!("volume XML: {e}"))?;
    let root = doc.root_element();
    fn child<'a, 'i>(n: roxmltree::Node<'a, 'i>, tag: &str) -> Option<roxmltree::Node<'a, 'i>> {
        n.children().find(|c| c.has_tag_name(tag))
    }
    let text = |n: Option<roxmltree::Node<'_, '_>>| {
        n.and_then(|c| c.text())
            .map(|s| s.trim().to_string())
            .unwrap_or_default()
    };
    let num = |tag: &str| text(child(root, tag)).parse::<u64>().unwrap_or(0);
    let target = child(root, "target");
    let format = target
        .and_then(|t| child(t, "format"))
        .and_then(|f| f.attribute("type"))
        .unwrap_or("raw")
        .to_string();
    let backing = child(root, "backingStore")
        .and_then(|b| child(b, "path"))
        .and_then(|p| p.text())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    Ok(VolXml {
        name: text(child(root, "name")),
        kind: root.attribute("type").unwrap_or("file").to_string(),
        format,
        capacity: num("capacity"),
        allocation: num("allocation"),
        backing,
    })
}

/// Where a disk's data comes from, per the domain XML.
#[derive(Debug, PartialEq)]
pub enum Src {
    File(String),
    Volume {
        pool: String,
        vol: String,
    },
    Empty,
    /// block device, network disk, ...: vmyard does not copy these.
    Other(String),
}

pub struct DiskSrc {
    pub target: String,
    pub device: String,
    pub src: Src,
}

pub fn parse_disk_sources(xml: &str) -> Result<Vec<DiskSrc>, String> {
    let doc = roxmltree::Document::parse(xml).map_err(|e| format!("bad domain XML: {e}"))?;
    let mut out = Vec::new();
    for disk in doc.descendants().filter(|n| n.has_tag_name("disk")) {
        let kind = disk.attribute("type").unwrap_or("file");
        let source = disk.children().find(|n| n.has_tag_name("source"));
        let src = match (kind, source) {
            (_, None) => Src::Empty,
            ("file", Some(s)) => s
                .attribute("file")
                .map(|f| Src::File(f.to_string()))
                .unwrap_or(Src::Empty),
            ("volume", Some(s)) => match (s.attribute("pool"), s.attribute("volume")) {
                (Some(p), Some(v)) => Src::Volume {
                    pool: p.to_string(),
                    vol: v.to_string(),
                },
                _ => Src::Other(kind.to_string()),
            },
            (k, Some(_)) => Src::Other(k.to_string()),
        };
        out.push(DiskSrc {
            target: disk
                .children()
                .find(|n| n.has_tag_name("target"))
                .and_then(|t| t.attribute("dev"))
                .unwrap_or("?")
                .to_string(),
            device: disk.attribute("device").unwrap_or("disk").to_string(),
            src,
        });
    }
    Ok(out)
}

/// Networks a domain's interfaces use (`<interface type='network'>`).
pub fn parse_networks(xml: &str) -> Result<Vec<String>, String> {
    let doc = roxmltree::Document::parse(xml).map_err(|e| format!("bad domain XML: {e}"))?;
    Ok(doc
        .descendants()
        .filter(|n| n.has_tag_name("interface") && n.attribute("type") == Some("network"))
        .filter_map(|i| i.children().find(|c| c.has_tag_name("source")))
        .filter_map(|s| s.attribute("network").map(String::from))
        .collect())
}

/// First useful line of a virsh error, without the "error: " prefix.
/// All error lines (virsh puts the real reason on the second one),
/// without the "error: " prefix, joined with ": ".
fn clean_err(stderr: &str) -> String {
    let parts: Vec<&str> = stderr
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(|l| l.strip_prefix("error: ").unwrap_or(l))
        .collect();
    if parts.is_empty() {
        "virsh failed".into()
    } else {
        parts.join(": ")
    }
}

/// "Key:   value" lines into a map.
fn kv(text: &str) -> HashMap<&str, &str> {
    text.lines()
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim(), v.trim()))
        .collect()
}

pub fn parse_dominfo(text: &str) -> DomInfo {
    let m = kv(text);
    let get = |k: &str| m.get(k).copied().unwrap_or("?").to_string();
    DomInfo {
        uuid: get("UUID"),
        state: get("State"),
        vcpus: get("CPU(s)"),
        max_mem_kib: m
            .get("Max memory")
            .and_then(|v| v.strip_suffix(" KiB"))
            .and_then(|n| n.trim().parse().ok()),
        autostart: get("Autostart"),
        persistent: get("Persistent"),
    }
}

/// Disks from domain XML. Uses an XML parser, never string matching.
pub fn parse_disks(xml: &str) -> Result<Vec<Disk>, String> {
    let doc = roxmltree::Document::parse(xml).map_err(|e| format!("bad domain XML: {e}"))?;
    let mut out = Vec::new();
    for disk in doc.descendants().filter(|n| n.has_tag_name("disk")) {
        let device = disk.attribute("device").unwrap_or("disk").to_string();
        let target = disk
            .children()
            .find(|n| n.has_tag_name("target"))
            .and_then(|t| t.attribute("dev"))
            .unwrap_or("?")
            .to_string();
        let source = disk
            .children()
            .find(|n| n.has_tag_name("source"))
            .and_then(|s| {
                s.attribute("file")
                    .or_else(|| s.attribute("dev"))
                    .or_else(|| s.attribute("name"))
                    .map(String::from)
                    .or_else(|| match (s.attribute("pool"), s.attribute("volume")) {
                        (Some(p), Some(v)) => Some(format!("{p}/{v}")),
                        _ => None,
                    })
            })
            .unwrap_or_else(|| "(empty)".to_string());
        out.push(Disk {
            target,
            device,
            source,
            capacity: None,
            allocation: None,
        });
    }
    Ok(out)
}

/// `domblkinfo --all` table: target -> (capacity, allocation) in bytes.
pub fn parse_blkinfo(text: &str) -> HashMap<String, (u64, u64)> {
    text.lines()
        .filter_map(|l| {
            let t: Vec<&str> = l.split_whitespace().collect();
            if t.len() < 3 {
                return None;
            }
            Some((t[0].to_string(), (t[1].parse().ok()?, t[2].parse().ok()?)))
        })
        .collect()
}

/// `snapshot-list` table: "Name  Creation Time  State" rows.
/// Time has spaces ("2026-12-04 10:00:00 +0100"), so name is the first
/// field and state the last.
pub fn parse_snapshot_table(text: &str) -> Vec<(String, String, String)> {
    text.lines()
        .filter_map(|l| {
            let t: Vec<&str> = l.split_whitespace().collect();
            if t.len() < 3 || t[0] == "Name" || t[0].starts_with('-') {
                return None;
            }
            let state = t[t.len() - 1];
            // "shut off" is two words.
            let (state, end) = if t.len() >= 4 && t[t.len() - 2] == "shut" {
                ("shutoff", t.len() - 2)
            } else {
                (state, t.len() - 1)
            };
            Some((t[0].to_string(), t[1..end].join(" "), state.to_string()))
        })
        .collect()
}

/// Linux interface name: 1-15 chars of letters, digits, '-', '_', '.'.
pub fn valid_ifname(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 15
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

fn is_mac(s: &str) -> bool {
    let p: Vec<&str> = s.split(':').collect();
    p.len() == 6
        && p.iter()
            .all(|x| x.len() == 2 && x.chars().all(|c| c.is_ascii_hexdigit()))
}

/// `domiflist` table: the MAC column (last field that looks like a MAC).
fn parse_iflist_macs(out: &str) -> Vec<String> {
    out.lines()
        .filter_map(|l| l.split_whitespace().rev().find(|w| is_mac(w)))
        .map(str::to_lowercase)
        .collect()
}

/// `net-dhcp-leases` table: the "IP address" column ("192.0.2.5/24").
fn parse_lease_ips(out: &str) -> Vec<String> {
    out.lines()
        .filter_map(|l| {
            l.split_whitespace().find(|w| {
                w.contains('/')
                    && w.split('/')
                        .next()
                        .is_some_and(|a| a.parse::<std::net::Ipv4Addr>().is_ok())
            })
        })
        .map(String::from)
        .collect()
}

/// `domifaddr` table: keep the Address column of ipv4/ipv6 rows.
pub fn parse_ifaddr(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|l| {
            let t: Vec<&str> = l.split_whitespace().collect();
            match t.as_slice() {
                [_, _, proto, addr, ..] if *proto == "ipv4" || *proto == "ipv6" => {
                    Some(addr.to_string())
                }
                _ => None,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn session_ip_parsers() {
        let ifl = " Interface   Type     Source   Model    MAC\n\
                   ------------------------------------------------\n \
                   vnet0       bridge   virbr0   virtio   52:54:00:AB:cd:01\n";
        assert_eq!(parse_iflist_macs(ifl), vec!["52:54:00:ab:cd:01"]);
        let leases = " Expiry Time           MAC address         Protocol   IP address          Hostname   Client ID or DUID\n\
                      ---------------------------------------------------------------------\n \
                      2026-12-05 21:00:00   52:54:00:ab:cd:01   ipv4       10.77.150.9/24      box        -\n";
        assert_eq!(parse_lease_ips(leases), vec!["10.77.150.9/24"]);
        assert!(parse_lease_ips("").is_empty());
        assert!(
            valid_ifname("virbr0")
                && !valid_ifname("a b")
                && !valid_ifname("x;y")
                && !valid_ifname("")
        );
        assert!(!valid_ifname("abcdefghijklmnop"));
    }

    use super::*;

    const DOMINFO: &str = "Id:             -\nName:           test\nUUID:           1234-abcd\n\
        State:          shut off\nCPU(s):         2\nMax memory:     6291456 KiB\n\
        Persistent:     yes\nAutostart:      disable\n";

    #[test]
    fn dominfo_fields() {
        let d = parse_dominfo(DOMINFO);
        assert_eq!(d.uuid, "1234-abcd");
        assert_eq!(d.state, "shut off");
        assert_eq!(d.vcpus, "2");
        assert_eq!(d.max_mem_kib, Some(6291456));
        assert_eq!(d.autostart, "disable");
        assert_eq!(d.persistent, "yes");
    }

    #[test]
    fn dominfo_missing_fields() {
        let d = parse_dominfo("");
        assert_eq!(d.state, "?");
        assert_eq!(d.max_mem_kib, None);
    }

    #[test]
    fn disks_from_xml() {
        let xml = r#"<domain><devices>
            <disk type='file' device='disk'><source file='/vm/my disk.qcow2'/><target dev='vda'/></disk>
            <disk type='file' device='cdrom'><target dev='sda'/></disk>
            <disk type='volume' device='disk'><source pool='default' volume='x.img'/><target dev='vdb'/></disk>
            <disk type='block' device='disk'><source dev='/dev/sdz'/><target dev='vdc'/></disk>
        </devices></domain>"#;
        let d = parse_disks(xml).unwrap();
        assert_eq!(d.len(), 4);
        assert_eq!(d[0].source, "/vm/my disk.qcow2"); // space kept
        assert_eq!(d[1].device, "cdrom");
        assert_eq!(d[1].source, "(empty)");
        assert_eq!(d[2].source, "default/x.img");
        assert_eq!(d[3].source, "/dev/sdz");
    }

    #[test]
    fn disks_bad_xml() {
        assert!(parse_disks("<domain>").is_err());
    }

    #[test]
    fn blkinfo_table() {
        let t = " Target   Capacity      Allocation    Physical\n\
                 ---------------------------------------------------\n\
                 vda      53687091200   32276611072   32276611072\n";
        let m = parse_blkinfo(t);
        assert_eq!(m.len(), 1);
        assert_eq!(m["vda"], (53687091200, 32276611072));
    }

    #[test]
    fn ifaddr_table() {
        let t = " Name       MAC address          Protocol     Address\n\
                 -------------------------------------------------------\n\
                 vnet0      52:54:00:aa:bb:cc    ipv4         192.0.2.5/24\n";
        assert_eq!(parse_ifaddr(t), vec!["192.0.2.5/24"]);
        assert!(parse_ifaddr("").is_empty());
    }

    #[test]
    fn snapshot_table_rows() {
        let t = " Name    Creation Time               State\n\
                 ---------------------------------------------------\n\
                 clean   2026-12-04 10:00:00 +0100   shutoff\n\
                 live    2026-12-04 11:00:00 +0100   running\n";
        let r = parse_snapshot_table(t);
        assert_eq!(r.len(), 2);
        assert_eq!(r[0].0, "clean");
        assert_eq!(r[0].1, "2026-12-04 10:00:00 +0100");
        assert_eq!(r[1].2, "running");
        assert!(parse_snapshot_table("").is_empty());
    }

    #[test]
    fn vol_xml_overlay() {
        let x = "<volume type='file'><name>box.qcow2</name><key>/p/box.qcow2</key>\
            <capacity unit='bytes'>21474836480</capacity><allocation unit='bytes'>1000</allocation>\
            <target><path>/p/box.qcow2</path><format type='qcow2'/></target>\
            <backingStore><path>/p/base.qcow2</path><format type='qcow2'/></backingStore></volume>";
        let v = parse_vol_xml(x).unwrap();
        assert_eq!(v.name, "box.qcow2");
        assert_eq!(v.format, "qcow2");
        assert_eq!(v.capacity, 21474836480);
        assert_eq!(v.allocation, 1000);
        assert_eq!(v.backing.as_deref(), Some("/p/base.qcow2"));
        let plain = "<volume><name>b</name><target><path>/p/b</path></target></volume>";
        let v = parse_vol_xml(plain).unwrap();
        assert_eq!(v.format, "raw");
        assert!(v.backing.is_none());
    }

    #[test]
    fn disk_sources() {
        let xml = r#"<domain><devices>
            <disk type='file' device='disk'><driver name='qemu' type='qcow2'/><source file='/vm/a b.qcow2'/><target dev='vda'/></disk>
            <disk type='file' device='cdrom'><target dev='sda'/></disk>
            <disk type='volume' device='disk'><source pool='default' volume='x.img'/><target dev='vdb'/></disk>
            <disk type='block' device='disk'><source dev='/dev/sdz'/><target dev='vdc'/></disk>
            <interface type='network'><source network='default'/></interface>
            <interface type='bridge'><source bridge='br0'/></interface>
        </devices></domain>"#;
        let d = parse_disk_sources(xml).unwrap();
        assert_eq!(d[0].src, Src::File("/vm/a b.qcow2".into()));
        assert_eq!(d[1].src, Src::Empty);
        assert_eq!(
            d[2].src,
            Src::Volume {
                pool: "default".into(),
                vol: "x.img".into()
            }
        );
        assert_eq!(d[3].src, Src::Other("block".into()));
        assert_eq!(parse_networks(xml).unwrap(), vec!["default"]);
    }

    #[test]
    fn error_prefix_removed() {
        assert_eq!(
            clean_err("error: failed to get domain 'x'\n"),
            "failed to get domain 'x'"
        );
        assert_eq!(clean_err(""), "virsh failed");
        assert_eq!(
            clean_err(
                "error: Failed to revert snapshot c\nerror: Cannot access storage file '/x.iso'\n\n"
            ),
            "Failed to revert snapshot c: Cannot access storage file '/x.iso'"
        );
    }
}
