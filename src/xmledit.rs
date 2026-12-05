//! Safe edits on libvirt domain XML.
//! The XML is parsed with roxmltree; edits replace exact byte ranges the
//! parser found. No XPath and no string search with user text.

use std::collections::HashMap;
use std::ops::Range;

/// Escape text for an XML attribute in single quotes or element text.
pub fn escape(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '\'' => o.push_str("&apos;"),
            '"' => o.push_str("&quot;"),
            c => o.push(c),
        }
    }
    o
}

/// Apply (range, new text) edits. Ranges must not overlap.
pub fn apply(text: &str, mut edits: Vec<(Range<usize>, String)>) -> Result<String, String> {
    edits.sort_by_key(|e| e.0.start);
    for w in edits.windows(2) {
        if w[0].0.end > w[1].0.start {
            return Err("internal: overlapping XML edits".into());
        }
    }
    let mut out = String::with_capacity(text.len());
    let mut pos = 0;
    for (r, new) in edits {
        out.push_str(&text[pos..r.start]);
        out.push_str(&new);
        pos = r.end;
    }
    out.push_str(&text[pos..]);
    Ok(out)
}

/// MAC addresses of a domain's interfaces, lowercase.
pub fn macs(xml: &str) -> Result<Vec<String>, String> {
    let doc = roxmltree::Document::parse(xml).map_err(|e| format!("bad domain XML: {e}"))?;
    Ok(doc
        .descendants()
        .filter(|n| {
            n.has_tag_name("mac") && n.parent().is_some_and(|p| p.has_tag_name("interface"))
        })
        .filter_map(|n| n.attribute("address"))
        .map(str::to_ascii_lowercase)
        .collect())
}

/// Make a domain XML ready to define as a new VM:
/// - new `<name>`
/// - remove `<uuid>` (libvirt makes a new one)
/// - with `new_mac`, remove every `<mac>` so libvirt makes new ones
/// - remove `<nvram>` (libvirt makes a fresh one; the old one belongs to the old VM)
/// - each `device='disk'` gets `<source file='NEW'/>` and `type='file'`;
///   `<backingStore>` is dropped (libvirt reads it from the image)
///
/// `disks` maps target (vda) to the new file path. Every disk must be in it.
pub fn as_new_vm(
    xml: &str,
    new_name: &str,
    disks: &HashMap<String, String>,
    new_mac: bool,
) -> Result<String, String> {
    let doc = roxmltree::Document::parse(xml).map_err(|e| format!("bad domain XML: {e}"))?;
    let root = doc.root_element();
    if !root.has_tag_name("domain") {
        return Err("not a domain XML".into());
    }
    let mut edits: Vec<(Range<usize>, String)> = Vec::new();

    let name = root
        .children()
        .find(|n| n.has_tag_name("name"))
        .ok_or("domain XML has no <name>")?;
    match name.first_child().filter(|t| t.is_text()) {
        Some(t) => edits.push((t.range(), escape(new_name))),
        None => return Err("domain <name> is empty".into()),
    }
    if let Some(u) = root.children().find(|n| n.has_tag_name("uuid")) {
        edits.push((u.range(), String::new()));
    }
    for n in root.descendants() {
        let drop = (new_mac
            && n.has_tag_name("mac")
            && n.parent().is_some_and(|p| p.has_tag_name("interface")))
            || (n.has_tag_name("nvram") && n.parent().is_some_and(|p| p.has_tag_name("os")));
        if drop {
            edits.push((n.range(), String::new()));
        }
    }

    let mut seen = 0;
    for disk in root.descendants().filter(|n| n.has_tag_name("disk")) {
        if disk.attribute("device").unwrap_or("disk") != "disk" {
            continue;
        }
        let target = disk
            .children()
            .find(|n| n.has_tag_name("target"))
            .and_then(|t| t.attribute("dev"))
            .ok_or("a disk has no target")?;
        let path = disks
            .get(target)
            .ok_or_else(|| format!("no new path for disk {target}"))?;
        let source = disk
            .children()
            .find(|n| n.has_tag_name("source"))
            .ok_or_else(|| format!("disk {target} has no source"))?;
        edits.push((source.range(), format!("<source file='{}'/>", escape(path))));
        match disk.attributes().find(|a| a.name() == "type") {
            Some(a) => edits.push((a.range_value(), "file".into())),
            None => return Err(format!("disk {target} has no type")),
        }
        for b in disk.children().filter(|n| n.has_tag_name("backingStore")) {
            edits.push((b.range(), String::new()));
        }
        seen += 1;
    }
    if seen != disks.len() {
        return Err(format!(
            "backup has {} disks, domain XML has {seen}",
            disks.len()
        ));
    }
    apply(xml, edits)
}

#[cfg(test)]
mod tests {
    use super::*;

    const XML: &str = "<domain type='kvm'>\n  <name>old</name>\n  <uuid>1111</uuid>\n  \
        <metadata><v:guest xmlns:v='urn:vmyard:1' user='tester'/></metadata>\n  \
        <os firmware='efi'><type>hvm</type><nvram>/var/lib/libvirt/qemu/nvram/old_VARS.fd</nvram></os>\n  \
        <devices>\n    \
        <disk type='volume' device='disk'><driver name='qemu' type='qcow2'/>\
        <source pool='default' volume='old.qcow2'/><backingStore type='file'><format type='qcow2'/>\
        <source file='/p/base.qcow2'/></backingStore><target dev='vda' bus='virtio'/></disk>\n    \
        <disk type='file' device='cdrom'><source file='/iso/x.iso'/><target dev='sda'/></disk>\n    \
        <interface type='network'><mac address='52:54:00:01:02:03'/><source network='default'/></interface>\n  \
        </devices>\n</domain>\n";

    fn map(t: &str, p: &str) -> HashMap<String, String> {
        HashMap::from([(t.to_string(), p.to_string())])
    }

    #[test]
    fn new_vm_xml() {
        let out = as_new_vm(XML, "new-1", &map("vda", "/p/new-1-vda.qcow2"), true).unwrap();
        let d = roxmltree::Document::parse(&out).unwrap();
        let r = d.root_element();
        let get = |t: &str| r.descendants().find(|n| n.has_tag_name(t));
        assert_eq!(get("name").unwrap().text(), Some("new-1"));
        assert!(get("uuid").is_none());
        assert!(get("mac").is_none());
        assert!(get("nvram").is_none());
        assert!(get("backingStore").is_none());
        let disk = r
            .descendants()
            .find(|n| n.has_tag_name("disk") && n.attribute("device") == Some("disk"))
            .unwrap();
        assert_eq!(disk.attribute("type"), Some("file"));
        let src = disk.children().find(|n| n.has_tag_name("source")).unwrap();
        assert_eq!(src.attribute("file"), Some("/p/new-1-vda.qcow2"));
        // cdrom and metadata untouched
        assert!(out.contains("/iso/x.iso"));
        assert!(out.contains("user='tester'"));
    }

    #[test]
    fn path_is_escaped() {
        let out = as_new_vm(XML, "n", &map("vda", "/p/a'b&<c>.qcow2"), true).unwrap();
        let d = roxmltree::Document::parse(&out).unwrap();
        let f = d
            .descendants()
            .find(|n| n.has_tag_name("source") && n.attribute("file").is_some())
            .unwrap();
        assert_eq!(f.attribute("file"), Some("/p/a'b&<c>.qcow2"));
    }

    #[test]
    fn mac_kept_or_dropped() {
        assert_eq!(macs(XML).unwrap(), vec!["52:54:00:01:02:03"]);
        let keep = as_new_vm(XML, "n", &map("vda", "/x"), false).unwrap();
        assert_eq!(macs(&keep).unwrap(), vec!["52:54:00:01:02:03"]);
        let new = as_new_vm(XML, "n", &map("vda", "/x"), true).unwrap();
        assert!(macs(&new).unwrap().is_empty());
    }

    #[test]
    fn missing_disk_map() {
        assert!(as_new_vm(XML, "n", &HashMap::new(), true).is_err());
        assert!(as_new_vm(XML, "n", &map("vdz", "/x"), true).is_err());
    }

    #[test]
    fn overlap_refused() {
        assert!(apply("abcdef", vec![(0..3, "x".into()), (2..4, "y".into())]).is_err());
        assert_eq!(
            apply("abcdef", vec![(4..6, "Z".into()), (0..1, "".into())]).unwrap(),
            "bcdZ"
        );
    }
}
