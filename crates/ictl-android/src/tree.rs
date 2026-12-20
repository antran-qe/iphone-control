//! The UI tree of an Android device, as `ictl_ui` reads an iPhone's.
//!
//! UiAutomator2's `source` is uiautomator XML; with `enableMultiWindows` every window (status bar,
//! app, keyboard, dialog) is one root under `<hierarchy>`. [`parse_hierarchy`] reads it as it is.
//! [`to_source`] turns it into an [`ictl_ui::Source`] in the iOS vocabulary: kinds as WDA names
//! them (spec 5.6), frames in dp. [`to_tree`] then lets [`Tree::of`] work out, the same way as on
//! iOS, which elements are kept and what covers what.
//!
//! What covers what comes from the windows. Each window becomes one node under an
//! `Application` root: the keyboard a `Keyboard`, a dialog an `Alert`, any other window that
//! leaves part of the screen free a `Popover`, the app a `Window`. The first three are what
//! `Tree::of` treats as overlays. It draws a node that comes later in the tree on top of one that
//! comes earlier, and the dump promises no order (on API 36 it lists the keyboard before the app
//! it covers), so the windows are put in stacking order here: app windows, popovers, alerts,
//! keyboard.

mod hierarchy;
mod kind;

pub use hierarchy::{AndroidNode, parse_hierarchy};

use crate::display::Display;
use ictl_ui::{Node, Rect, Rotation, ScreenSize, Source, Tree, View};

/// Status bar, navigation bar, notification shade: left out, except for its dialogs.
const SYSTEM_UI: &str = "com.android.systemui";
/// A window that spans the screen's width and at least this share of its height is the app,
/// also when it stops at the status bar or the navigation bar.
const FULL_SCREEN_SHARE: f64 = 0.9;

/// What the mapping needs to know about the device beyond the XML.
#[derive(Debug, Clone, Copy)]
pub struct MapCtx<'a> {
    /// The display the tree was read on: px to dp, and the screen.
    pub display: &'a Display,
    /// The package of the current input method; its window is the keyboard.
    pub ime_package: Option<&'a str>,
    /// Packages whose windows are system dialogs (permission prompts and the like).
    pub dialog_packages: &'a [String],
}

/// The dump as an `ictl_ui` source: one `Application` root the size of the screen, and under it
/// one node per window in stacking order (see the module docs). SystemUI is left out, except a
/// SystemUI dialog.
pub fn to_source(xml: &str, ctx: &MapCtx) -> Result<Source, String> {
    let screen = ctx.display.screen();
    let mut windows: Vec<(Layer, Node)> = parse_hierarchy(xml)?.iter().filter_map(|w| window(w, ctx)).collect();
    // Stable: windows of one layer keep the order of the dump.
    windows.sort_by_key(|(layer, _)| *layer);
    let app = Node {
        kind: "Application".into(),
        frame: Rect { x: 0.0, y: 0.0, w: screen.width, h: screen.height },
        children: windows.into_iter().map(|(_, n)| n).collect(),
        ..Node::default()
    };
    Ok(Source { roots: vec![app], ..Source::default() })
}

/// [`to_source`], then [`Tree::of`]. uiautomator gives coordinates in the current orientation,
/// so the tree needs no turning: `Portrait` leaves it as it is.
pub fn to_tree(xml: &str, ctx: &MapCtx) -> Result<Tree, String> {
    let view = View { screen: ctx.display.screen(), rotation: Some(Rotation::Portrait) };
    Ok(Tree::of(&to_source(xml, ctx)?, view))
}

/// Where a window stacks; declared bottom to top.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Layer {
    App,
    Popover,
    Alert,
    Keyboard,
}

impl Layer {
    fn kind(self) -> &'static str {
        match self {
            Layer::App => "Window",
            Layer::Popover => "Popover",
            Layer::Alert => "Alert",
            Layer::Keyboard => "Keyboard",
        }
    }
}

/// One window as a node of its kind, with the window's root under it; `None` for SystemUI.
fn window(root: &AndroidNode, ctx: &MapCtx) -> Option<(Layer, Node)> {
    let dialog_ids =
        root.nodes().any(|n| n.resource_id.ends_with(":id/alertTitle") || n.resource_id == "android:id/button1");
    let system_ui = root.package == SYSTEM_UI;
    if system_ui && !dialog_ids {
        return None;
    }
    let frame = frame(root.bounds_px, ctx.display);
    let layer = if ctx.ime_package == Some(root.package.as_str()) {
        Layer::Keyboard
    } else if covers_screen(frame, ctx.display.screen()) {
        // The app, also when it belongs to a dialog package (the permission manager screens
        // do). A full-screen `Alert` would show no alert anyway: `Tree::of` leaves out
        // elements that fill the screen.
        Layer::App
    } else if dialog_ids || ctx.dialog_packages.contains(&root.package) {
        Layer::Alert
    } else {
        Layer::Popover
    };
    // An alert is named by its first text, as iOS names it by its title: the title of an
    // AlertDialog, the question of a permission prompt.
    let label = match layer {
        Layer::Alert => root.nodes().map(label).find(|l| !l.is_empty()).unwrap_or_default(),
        _ => String::new(),
    };
    let content = node(root, ctx.display, system_ui)?;
    // The package is the window's name: a covered element says what covers it (the keyboard's
    // first text is a button of its toolbar), and the keyboard or a popover is listed.
    let name = root.package.trim().to_owned();
    Some((layer, Node { kind: layer.kind().into(), label, name, value: String::new(), frame, children: vec![content] }))
}

/// `n` and what is under it as `ictl_ui` nodes; SystemUI nodes are left out unless
/// `keep_system_ui` (a SystemUI dialog).
fn node(n: &AndroidNode, display: &Display, keep_system_ui: bool) -> Option<Node> {
    if n.package == SYSTEM_UI && !keep_system_ui {
        return None;
    }
    let kind = kind::of(n);
    let value = if kind::FIELDS.contains(&kind) {
        n.text.trim().to_owned()
    } else if n.checkable {
        if n.checked { "1" } else { "0" }.to_owned()
    } else {
        String::new()
    };
    let label = label(n);
    // A layout's id is no text: a node without a label that does nothing has no name, so it is
    // not listed (spec 5.6 leaves out containers without text). An id still names whatever can be
    // tapped, scrolled, checked or typed into.
    let acts = n.clickable || n.scrollable || n.checkable || kind::FIELDS.contains(&kind);
    let name = if label.is_empty() && !acts { String::new() } else { name(&n.resource_id) };
    Some(Node {
        kind: kind.into(),
        label,
        name,
        value,
        frame: frame(n.bounds_px, display),
        children: n.children.iter().filter_map(|c| node(c, display, keep_system_ui)).collect(),
    })
}

/// `content-desc`, or the text when there is none.
fn label(n: &AndroidNode) -> String {
    let desc = n.content_desc.trim();
    if desc.is_empty() { n.text.trim() } else { desc }.to_owned()
}

/// The resource id without its `<package>:id/` (the package is not always the node's own:
/// `android:id/title`, AppCompat's `<app>:id/alertTitle`).
fn name(resource_id: &str) -> String {
    resource_id.split_once(":id/").map_or(resource_id, |(_, name)| name).trim().to_owned()
}

fn frame([l, t, r, b]: [i32; 4], display: &Display) -> Rect {
    let (x, y) = display.to_dp((f64::from(l), f64::from(t)));
    let (w, h) = display.to_dp((f64::from(r - l), f64::from(b - t)));
    Rect { x, y, w, h }
}

fn covers_screen(f: Rect, screen: ScreenSize) -> bool {
    f.x <= 1.0 && f.x + f.w >= screen.width - 1.0 && f.h >= screen.height * FULL_SCREEN_SHARE
}
