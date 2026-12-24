//! uiautomator XML read as it is: one [`AndroidNode`] tree per window.

use quick_xml::{XmlVersion, events::BytesStart, events::Event};

/// Deeper nodes are not read: the walks over the tree recurse, and a device tree is far less
/// deep than this (UiAutomator2 itself stops at 70 by default).
const MAX_DEPTH: usize = 512;

/// One node of a uiautomator dump, with the attributes the mapping uses. Text is as the device
/// gave it, not trimmed.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AndroidNode {
    /// The full class name: `android.widget.TextView`.
    pub class: String,
    pub package: String,
    /// `<package>:id/<name>`, or empty.
    pub resource_id: String,
    pub text: String,
    pub content_desc: String,
    /// The accessibility pane title: set on the root of a dialog (Compose too), a sheet, a
    /// status bar.
    pub pane_title: String,
    /// `[left, top, right, bottom]` in px, in the current orientation.
    pub bounds_px: [i32; 4],
    pub clickable: bool,
    pub scrollable: bool,
    pub checkable: bool,
    pub checked: bool,
    /// The `enabled` attribute: `true` when the dump has none (what the parser gives; a node
    /// made with `Default` has no attribute to read and is `false`).
    pub enabled: bool,
    pub selected: bool,
    pub password: bool,
    pub focused: bool,
    /// `text` is the hint of an empty field, not what was typed.
    pub showing_hint: bool,
    pub children: Vec<AndroidNode>,
}

impl AndroidNode {
    /// Itself and every descendant, depth first in dump order.
    pub fn nodes(&self) -> impl Iterator<Item = &AndroidNode> {
        let mut stack = vec![self];
        std::iter::from_fn(move || {
            let n = stack.pop()?;
            stack.extend(n.children.iter().rev());
            Some(n)
        })
    }
}

/// The windows of a dump: the children of `<hierarchy>`. With `enableMultiWindows` each one is
/// the root of one window (status bar, app, keyboard, dialog), in no promised order.
///
/// XML that does not parse (a malformed attribute or entity included), ends early, has no
/// `<hierarchy>`, has `bounds` that are not `[l,t][r,b]` or nests deeper than 512 is an error: a
/// tree read in part, or with nodes in the wrong place, would look like a different screen.
pub fn parse_hierarchy(xml: &str) -> Result<Vec<AndroidNode>, String> {
    let mut reader = quick_xml::Reader::from_str(xml);
    let mut roots = Vec::new();
    // The nodes not closed yet.
    let mut open: Vec<AndroidNode> = Vec::new();
    // Inside `<hierarchy>`; whether one was seen at all.
    let (mut inside, mut seen) = (false, false);
    loop {
        let event = reader.read_event().map_err(|e| format!("bad XML at {}: {e}", reader.buffer_position()))?;
        let (e, empty) = match event {
            Event::Start(e) => (e, false),
            Event::Empty(e) => (e, true),
            Event::End(_) => {
                match open.pop() {
                    Some(n) => attach(&mut roots, &mut open, n),
                    None => inside = false,
                }
                continue;
            }
            Event::Eof if inside || !open.is_empty() => return Err("the XML ends inside the hierarchy".into()),
            Event::Eof if !seen => return Err("no <hierarchy> in the XML".into()),
            Event::Eof => return Ok(roots),
            _ => continue,
        };
        if !inside && open.is_empty() {
            if e.name().as_ref() != "hierarchy" || seen {
                return Err(format!("<{}> outside the one <hierarchy>", e.name().as_ref()));
            }
            seen = true;
            inside = !empty;
            continue;
        }
        if open.len() >= MAX_DEPTH {
            return Err(format!("the hierarchy is deeper than {MAX_DEPTH}"));
        }
        let n = node(&e).map_err(|err| format!("bad node at {}: {err}", reader.buffer_position()))?;
        if empty {
            attach(&mut roots, &mut open, n);
        } else {
            open.push(n);
        }
    }
}

fn attach(roots: &mut Vec<AndroidNode>, open: &mut [AndroidNode], n: AndroidNode) {
    match open.last_mut() {
        Some(parent) => parent.children.push(n),
        None => roots.push(n),
    }
}

fn node(e: &BytesStart) -> Result<AndroidNode, String> {
    let mut n = AndroidNode { enabled: true, ..AndroidNode::default() };
    for a in e.attributes() {
        let a = a.map_err(|err| err.to_string())?;
        let value = a.normalized_value(XmlVersion::Implicit1_0).map_err(|err| err.to_string())?.into_owned();
        let flag = value == "true";
        match a.key.as_ref() {
            "class" => n.class = value,
            "package" => n.package = value,
            "resource-id" => n.resource_id = value,
            "text" => n.text = value,
            "content-desc" => n.content_desc = value,
            "pane-title" => n.pane_title = value,
            "bounds" => n.bounds_px = bounds(&value).ok_or_else(|| format!("bounds {value:?} are not [l,t][r,b]"))?,
            "clickable" => n.clickable = flag,
            "scrollable" => n.scrollable = flag,
            "checkable" => n.checkable = flag,
            "checked" => n.checked = flag,
            "enabled" => n.enabled = flag,
            "selected" => n.selected = flag,
            "password" => n.password = flag,
            "focused" => n.focused = flag,
            "showing-hint" => n.showing_hint = flag,
            _ => {}
        }
    }
    // The tag is the class too; the attribute wins when both are there.
    if n.class.is_empty() {
        n.class = e.name().as_ref().to_owned();
    }
    Ok(n)
}

/// `[0,210][1080,378]` as `[left, top, right, bottom]`.
fn bounds(s: &str) -> Option<[i32; 4]> {
    let (a, b) = s.trim().strip_prefix('[')?.strip_suffix(']')?.split_once("][")?;
    let point = |p: &str| -> Option<(i32, i32)> {
        let (x, y) = p.split_once(',')?;
        Some((x.trim().parse().ok()?, y.trim().parse().ok()?))
    };
    let ((l, t), (r, b)) = (point(a)?, point(b)?);
    Some([l, t, r, b])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounds_are_read() {
        assert_eq!(bounds("[0,210][1080,378]"), Some([0, 210, 1080, 378]));
        assert_eq!(bounds("[-5,0][10,20]"), Some([-5, 0, 10, 20]));
        for bad in ["", "[0,0]", "[0,0][1,x]", "0,0][1,1]", "[0,0][1,1"] {
            assert_eq!(bounds(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn an_empty_hierarchy_has_no_windows() {
        assert_eq!(parse_hierarchy("<hierarchy rotation=\"0\" />"), Ok(Vec::new()));
        assert_eq!(parse_hierarchy("<?xml version='1.0' ?>\r\n<hierarchy></hierarchy>\r\n"), Ok(Vec::new()));
        assert!(parse_hierarchy("<hierarchy></hierarchy><hierarchy></hierarchy>").is_err(), "two hierarchies");
    }

    #[test]
    fn a_malformed_attribute_entity_or_bounds_is_an_error() {
        for bad in [
            r#"<hierarchy><node text="a &bogus; b" bounds="[0,0][1,1]" /></hierarchy>"#,
            r#"<hierarchy><node text="unquoted bounds="[0,0][1,1]" /></hierarchy>"#,
            r#"<hierarchy><node text=x bounds="[0,0][1,1]" /></hierarchy>"#,
            r#"<hierarchy><node text="" bounds="[0,0][1080]" /></hierarchy>"#,
        ] {
            assert!(parse_hierarchy(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn attributes_are_unescaped_and_the_tag_stands_in_for_a_missing_class() {
        let xml = r#"<hierarchy><android.view.View text="Sound &amp; vibration" bounds="[1,2][3,4]" checked="true" pane-title="Dialog" showing-hint="true" /></hierarchy>"#;
        let n = &parse_hierarchy(xml).unwrap()[0];
        assert_eq!((n.class.as_str(), n.text.as_str()), ("android.view.View", "Sound & vibration"));
        assert_eq!(n.bounds_px, [1, 2, 3, 4]);
        assert_eq!(n.pane_title, "Dialog");
        assert!(n.checked && !n.checkable && n.showing_hint);
    }

    #[test]
    fn hierarchy_reads_enabled() {
        let xml = r#"<hierarchy><node enabled="false" bounds="[0,0][1,1]" /><node enabled="true" bounds="[0,0][1,1]" /><node bounds="[0,0][1,1]" /></hierarchy>"#;
        let enabled: Vec<bool> = parse_hierarchy(xml).unwrap().iter().map(|n| n.enabled).collect();
        assert_eq!(enabled, [false, true, true]);
    }
}
