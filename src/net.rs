//! Phase 8a: libvirt networks (list, create, start, stop, delete).
//! `isolated` networks have no route out: guests reach only each other
//! and the host. Good for attack/defense test labs.

use crate::preset::word;
use crate::sys;
use crate::virsh::{Virsh, parse_networks};
use clap::ValueEnum;
use std::net::Ipv4Addr;

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Mode {
    /// Guests reach the internet through the host (NAT)
    Nat,
    /// No way out: guests and host only
    Isolated,
}

/// Parsed "10.77.0.0/24".
#[derive(Debug, PartialEq)]
pub struct Subnet {
    pub net: Ipv4Addr,
    pub prefix: u8,
}

impl Subnet {
    pub fn parse(s: &str) -> Result<Self, String> {
        let (a, p) = s
            .split_once('/')
            .ok_or_else(|| format!("subnet {s:?}: use a.b.c.d/prefix, e.g. 10.77.0.0/24"))?;
        let net: Ipv4Addr = a
            .parse()
            .map_err(|_| format!("subnet {s:?}: bad address"))?;
        let prefix: u8 = p.parse().map_err(|_| format!("subnet {s:?}: bad prefix"))?;
        if !(16..=28).contains(&prefix) {
            return Err("subnet prefix: 16-28".into());
        }
        if !net.is_private() {
            return Err(format!(
                "subnet {s:?}: use a private range (10/8, 172.16/12, 192.168/16)"
            ));
        }
        let mask = u32::MAX << (32 - prefix);
        if u32::from(net) & !mask != 0 {
            return Err(format!(
                "subnet {s:?}: host bits set; did you mean {}/{prefix}?",
                Ipv4Addr::from(u32::from(net) & mask)
            ));
        }
        Ok(Self { net, prefix })
    }

    fn mask(&self) -> Ipv4Addr {
        Ipv4Addr::from(u32::MAX << (32 - self.prefix))
    }

    /// (gateway, dhcp start, dhcp end): .1, .2, last before broadcast.
    fn hosts(&self) -> (Ipv4Addr, Ipv4Addr, Ipv4Addr) {
        let n = u32::from(self.net);
        let size = 1u32 << (32 - self.prefix);
        (
            Ipv4Addr::from(n + 1),
            Ipv4Addr::from(n + 2),
            Ipv4Addr::from(n + size - 2),
        )
    }
}

/// Network XML. `name` is validated; addresses come from `Subnet`.
pub fn network_xml(name: &str, s: &Subnet, mode: Mode) -> String {
    let (gw, start, end) = s.hosts();
    let fwd = match mode {
        Mode::Nat => "  <forward mode='nat'/>\n",
        Mode::Isolated => "",
    };
    format!(
        "<network>\n  <name>{name}</name>\n{fwd}  <bridge stp='on' delay='0'/>\n  \
         <ip address='{gw}' netmask='{}'>\n    <dhcp>\n      \
         <range start='{start}' end='{end}'/>\n    </dhcp>\n  </ip>\n</network>\n",
        s.mask()
    )
}

fn check(name: &str) -> Result<(), (i32, String)> {
    word("network", name).map_err(|e| (2, e))
}

fn report(r: Result<(), (i32, String)>) -> i32 {
    match r {
        Ok(()) => 0,
        Err((c, e)) if e == "Cancelled" => {
            println!("Cancelled");
            c
        }
        Err((c, e)) => {
            eprintln!("error: {e}");
            c
        }
    }
}

/// VMs whose config uses this network.
fn users(v: &Virsh, net: &str) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    for vm in v.list_names()? {
        if parse_networks(&v.dumpxml(&vm)?)?.iter().any(|n| n == net) {
            out.push(vm);
        }
    }
    Ok(out)
}

pub fn list(v: &Virsh) -> i32 {
    report((|| {
        let names = v.net_names().map_err(|e| (1, e))?;
        println!(
            "{:<20} {:<8} {:<9} {:<12} USED BY",
            "NAME", "ACTIVE", "AUTOSTART", "BRIDGE"
        );
        for n in names {
            let info = v.table(&["net-info", "--network", &n]).unwrap_or_default();
            let get = |k: &str| {
                info.lines()
                    .filter_map(|l| l.split_once(':'))
                    .find(|(a, _)| a.trim() == k)
                    .map(|(_, b)| b.trim().to_string())
                    .unwrap_or_else(|| "?".into())
            };
            let used = users(v, &n).unwrap_or_default().join(", ");
            println!(
                "{n:<20} {:<8} {:<9} {:<12} {used}",
                get("Active"),
                get("Autostart"),
                get("Bridge")
            );
        }
        Ok(())
    })())
}

pub fn create(v: &Virsh, name: &str, subnet: &str, mode: Mode, autostart: bool) -> i32 {
    report((|| {
        check(name)?;
        let s = Subnet::parse(subnet).map_err(|e| (2, e))?;
        if v.net_names().map_err(|e| (1, e))?.iter().any(|n| n == name) {
            return Err((1, format!("network {name:?} already exists")));
        }
        let xml = network_xml(name, &s, mode);
        if v.is_dry_run() {
            println!("[dry-run] would define network:\n{xml}");
            return Ok(());
        }
        let tmp = sys::TempDir::new("net").map_err(|e| (1, e))?;
        let f = tmp.0.join("net.xml");
        sys::write_private_file(&f, xml.as_bytes()).map_err(|e| (1, e))?;
        let f_s = sys::path_str(&f).map_err(|e| (1, e))?;
        v.act(&["net-define", "--file", f_s]).map_err(|e| (1, e))?;
        if let Err(e) = v.act(&["net-start", "--network", name]) {
            let _ = v.act(&["net-undefine", "--network", name]);
            return Err((1, format!("{e} (network removed again; subnet in use?)")));
        }
        if autostart {
            v.act(&["net-autostart", "--network", name])
                .map_err(|e| (1, e))?;
        }
        let kind = if mode == Mode::Isolated {
            "isolated"
        } else {
            "NAT"
        };
        println!("Network {name} ({kind}, {subnet}) created and started");
        println!("Use it in a preset: network = \"{name}\"");
        Ok(())
    })())
}

pub fn start(v: &Virsh, name: &str) -> i32 {
    report((|| {
        check(name)?;
        if v.net_active(name) {
            println!("{name} is already active");
            return Ok(());
        }
        v.act(&["net-start", "--network", name])
            .map_err(|e| (1, e))?;
        println!("Network {name} started");
        Ok(())
    })())
}

pub fn stop(v: &Virsh, name: &str, yes: bool) -> i32 {
    report((|| {
        check(name)?;
        if !v.net_active(name) {
            println!("{name} is not active");
            return Ok(());
        }
        let u = users(v, name).map_err(|e| (1, e))?;
        let q = if u.is_empty() {
            format!("Stop network {name}?")
        } else {
            format!(
                "Stop network {name}? VMs {} lose their network.",
                u.join(", ")
            )
        };
        if !sys::confirm(&q, yes) {
            return Err((1, "Cancelled".into()));
        }
        v.act(&["net-destroy", "--network", name])
            .map_err(|e| (1, e))?;
        println!("Network {name} stopped");
        Ok(())
    })())
}

pub fn delete(v: &Virsh, name: &str, yes: bool) -> i32 {
    report((|| {
        check(name)?;
        if !v.net_names().map_err(|e| (1, e))?.iter().any(|n| n == name) {
            return Err((1, format!("no network named {name:?}")));
        }
        let u = users(v, name).map_err(|e| (1, e))?;
        if !u.is_empty() {
            return Err((1, format!("network {name} is used by {}", u.join(", "))));
        }
        if !sys::confirm(&format!("Delete network {name}?"), yes) {
            return Err((1, "Cancelled".into()));
        }
        if v.net_active(name) {
            v.act(&["net-destroy", "--network", name])
                .map_err(|e| (1, e))?;
        }
        v.act(&["net-undefine", "--network", name])
            .map_err(|e| (1, e))?;
        println!("Network {name} deleted");
        Ok(())
    })())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subnets() {
        let s = Subnet::parse("10.77.0.0/24").unwrap();
        assert_eq!(s.mask(), Ipv4Addr::new(255, 255, 255, 0));
        assert_eq!(
            s.hosts(),
            (
                Ipv4Addr::new(10, 77, 0, 1),
                Ipv4Addr::new(10, 77, 0, 2),
                Ipv4Addr::new(10, 77, 0, 254)
            )
        );
        for bad in [
            "10.77.0.5/24",
            "8.8.8.0/24",
            "10.0.0.0/8",
            "10.0.0.0/30",
            "x/24",
            "10.0.0.0",
        ] {
            assert!(Subnet::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn xml_modes() {
        let s = Subnet::parse("10.77.150.0/24").unwrap();
        let iso = network_xml("lab", &s, Mode::Isolated);
        assert!(!iso.contains("forward"));
        let nat = network_xml("lab", &s, Mode::Nat);
        assert!(nat.contains("<forward mode='nat'/>"));
        let d = roxmltree::Document::parse(&iso).unwrap();
        let ip = d.descendants().find(|n| n.has_tag_name("ip")).unwrap();
        assert_eq!(ip.attribute("address"), Some("10.77.150.1"));
        assert_eq!(ip.attribute("netmask"), Some("255.255.255.0"));
    }
}
