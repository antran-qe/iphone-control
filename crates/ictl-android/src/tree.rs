//! The UI tree of an Android device, as `ictl_ui` reads an iPhone's.
//!
//! UiAutomator2's `source` is uiautomator XML; with `enableMultiWindows` every window (status bar,
//! app, keyboard, dialog) is one root under `<hierarchy>`. [`parse_hierarchy`] reads it as it is.
//! [`to_source`] turns it into an [`ictl_ui::Source`] in the iOS vocabulary: kinds as WDA names
//! them (spec 5.6), frames in dp. [`to_tree`] then lets [`Tree::of`] work out, the same way as on
//! iOS, which elements are kept and what covers what.
//!
//! What covers what comes from the windows. Each window becomes one node under an
//! `Application` root:
//!
//! - the app: `Window`;
//! - the system bars (SystemUI's status bar, navigation bar and heads-up notifications, and the
//!   navigation bar Launcher3 draws in its taskbar window on API 36): `Toolbar`, with every text
//!   cleared, so they cover the app but list nothing (spec 5.6);
//! - any other window that leaves part of the screen free: `Popover`;
//! - a dialog: `Alert`, whatever its size (an AlertDialog's ids, a dialog package, a pane title
//!   near the window's root; deeper down, a pane title counts only in a window that leaves part of
//!   the screen free);
//! - the keyboard: `Keyboard`.
//!
//! `Tree::of` treats `Toolbar` as a floating bar and the last three as modal overlays, and draws a
//! node that comes later in the tree on top of one that comes earlier. The dump lists the windows
//! top first (on API 36 the status bar, then the keyboard, then the app it covers), and promises no
//! order across kinds, so the windows are put in stacking order here: by layer in the order above,
//! and within a layer bottom first (the reverse of the dump).
//!
//! A window that takes up much of the screen is no blocker in `Tree::of` (it skips anything over
//! half the screen, which on iOS is a background). For a keyboard, popover or alert, that would
//! leave only its inner keys and buttons to cover the app, with gaps between them, so such a
//! window gets slabs that tile it, each small enough to block. A slab carries the window's package
//! as label and name: a blocked tap names it, and `Tree::of` does not list it.

mod hierarchy;
mod kind;

pub use hierarchy::{AndroidNode, parse_hierarchy};

use crate::display::Display;
use ictl_ui::{Node, Rect, Rotation, ScreenSize, Source, Tree, View};

/// Status bar, navigation bar, heads-up notifications: covers, but lists nothing, except its
/// dialogs.
const SYSTEM_UI: &str = "com.android.systemui";
/// The root of Launcher3's taskbar window, which draws the 3-button navigation bar on API 36
/// (Pixel images, also on phones).
const TASKBAR_ID: &str = ":id/taskbar_container";
/// A window that has at least this share of the screen's width and of its height is the app. Not
/// the whole screen: an app window can stop at both system bars (11% of the emulator's height) or
/// at a display cutout in landscape (6% of its width).
const FULL_SCREEN_SHARE: f64 = 0.85;
/// How deep under a window's root a pane title still names the window: a Compose dialog has its
/// title 6 levels down; an app's search suggestions in `keyboard-up` are 16 levels down.
const PANE_DEPTH: usize = 8;
/// An overlay window that takes up this share of the screen or more is tiled with slabs.
const SLAB_FROM: f64 = 0.4;
/// The most of the screen one slab covers: below the half that `Tree::of` ignores.
const SLAB_MAX: f64 = 0.4;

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
/// one node per window in stacking order (see the module docs).
pub fn to_source(xml: &str, ctx: &MapCtx) -> Result<Source, String> {
    let screen = ctx.display.screen();
    // The dump is top first: reversed, each layer is bottom first, and the sort is stable.
    let mut windows: Vec<(Layer, Node)> = parse_hierarchy(xml)?.iter().rev().map(|w| window(w, ctx)).collect();
    // Across layers the order is fixed. One case it gets wrong: an autocomplete list (a popover)
    // that an alert's text field opens goes under the alert, which then covers it.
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
    Bars,
    Popover,
    Alert,
    Keyboard,
}

impl Layer {
    fn kind(self) -> &'static str {
        match self {
            Layer::App => "Window",
            // `Tree::of` makes a `Toolbar` and what is in it floating blockers: they cover the
            // app's plain and scrolling elements, not a keyboard or a dialog.
            Layer::Bars => "Toolbar",
            Layer::Popover => "Popover",
            Layer::Alert => "Alert",
            Layer::Keyboard => "Keyboard",
        }
    }
}

/// One window as a node of its kind, with the window's root under it.
fn window(root: &AndroidNode, ctx: &MapCtx) -> (Layer, Node) {
    let screen = ctx.display.screen();
    let frame = frame(root.bounds_px, ctx.display);
    let dialog_ids =
        root.nodes().any(|n| n.resource_id.ends_with(":id/alertTitle") || n.resource_id == "android:id/button1");
    let system_ui = root.package == SYSTEM_UI;
    let covers = covers_screen(frame, screen);
    let layer = if (system_ui && !dialog_ids) || (!covers && is_taskbar(root)) {
        Layer::Bars
    } else if ctx.ime_package == Some(root.package.as_str()) {
        Layer::Keyboard
    } else if dialog_ids || ctx.dialog_packages.contains(&root.package) || has_pane_title(root, PANE_DEPTH) {
        // Before the size: a dialog with a long list can be nearly as big as the screen. A pane
        // title marks a dialog in any language, Compose ones too, which have no ids; near the
        // root it is the dialog's own. A full-screen window of a dialog package (the permission
        // manager screens) becomes an `Alert` too; while it fills the screen `Tree::of` does not
        // list it, so `alert()` stays `None`.
        Layer::Alert
    } else if covers {
        Layer::App
    } else if has_pane_title(root, usize::MAX) {
        // A pane title deep in the window only after the size: an app's own panes have titles
        // too ("Showing search suggestions", 16 levels down the Settings search window in
        // `keyboard-up`).
        Layer::Alert
    } else {
        Layer::Popover
    };
    // In a bar every text is cleared; elsewhere only SystemUI's, except in its own dialogs.
    let text = match layer {
        Layer::Bars => Text::None,
        _ if system_ui => Text::All,
        _ => Text::NotSystemUi,
    };
    // An alert is named by its first text, as iOS names it by its title: the title of an
    // AlertDialog, the question of a permission prompt.
    let label = match layer {
        Layer::Alert => root.nodes().filter(|n| text.keeps(n)).map(label).find(|l| !l.is_empty()).unwrap_or_default(),
        _ => String::new(),
    };
    // The package is the window's name: a covered element says what covers it (the keyboard's
    // first text is a button of its toolbar), and the keyboard or a popover is listed.
    let name = if layer == Layer::Bars { String::new() } else { root.package.trim().to_owned() };
    let mut children = match layer {
        Layer::Keyboard | Layer::Popover | Layer::Alert => slabs(frame, screen, &root.package),
        Layer::App | Layer::Bars => Vec::new(),
    };
    children.push(node(root, ctx.display, text));
    (layer, Node { kind: layer.kind().into(), label, name, value: String::new(), frame, children })
}

/// Which texts of a window are kept.
#[derive(Debug, Clone, Copy)]
enum Text {
    All,
    NotSystemUi,
    None,
}

impl Text {
    fn keeps(self, n: &AndroidNode) -> bool {
        match self {
            Text::All => true,
            Text::NotSystemUi => n.package != SYSTEM_UI,
            Text::None => false,
        }
    }
}

/// Whether `n` or a node at most `depth` levels under it has a pane title.
fn has_pane_title(n: &AndroidNode, depth: usize) -> bool {
    !n.pane_title.trim().is_empty() || (depth > 0 && n.children.iter().any(|c| has_pane_title(c, depth - 1)))
}

/// Launcher3's taskbar: the window's own `taskbar_container` is its root or at most two levels
/// under it (one in `navbar-three-button`). An app's own view with that id deeper down does not count.
fn is_taskbar(root: &AndroidNode) -> bool {
    let id = format!("{}{TASKBAR_ID}", root.package);
    let near_root = root.children.iter().flat_map(|c| std::iter::once(c).chain(&c.children));
    std::iter::once(root).chain(near_root).any(|n| n.resource_id == id)
}

/// Strips that tile what is on screen of a window taking up [`SLAB_FROM`] of the screen or more,
/// each at most [`SLAB_MAX`] of it; none for a smaller window.
///
/// A slab is labelled and named with the window's package, so a tap it blocks says what blocks
/// it. `Tree::of` lists no `Other` whose label is its name and looks like an identifier (dots), so
/// the slabs are not elements. A package without a dot (`android`) would be listed: its slabs
/// stay without text.
fn slabs(frame: Rect, screen: ScreenSize, package: &str) -> Vec<Node> {
    let (x0, y0) = (frame.x.max(0.0), frame.y.max(0.0));
    let (x1, y1) = ((frame.x + frame.w).min(screen.width), (frame.y + frame.h).min(screen.height));
    let (w, h) = (x1 - x0, y1 - y0);
    let screen_area = screen.width * screen.height;
    if w <= 0.0 || h <= 0.0 || w * h < screen_area * SLAB_FROM {
        return Vec::new();
    }
    let n = (w * h / (screen_area * SLAB_MAX)).ceil();
    let text = if package.contains('.') { package.trim() } else { "" };
    (0..n as usize)
        .map(|i| Node {
            kind: "Other".into(),
            label: text.to_owned(),
            name: text.to_owned(),
            frame: Rect { x: x0, y: y0 + h * i as f64 / n, w, h: h / n },
            ..Node::default()
        })
        .collect()
}

/// `n` and what is under it as `ictl_ui` nodes, with the texts `text` keeps; a node without
/// them keeps its kind and frame.
fn node(n: &AndroidNode, display: &Display, text: Text) -> Node {
    let kind = kind::of(n);
    let frame = frame(n.bounds_px, display);
    let children = n.children.iter().map(|c| node(c, display, text)).collect();
    if !text.keeps(n) {
        return Node { kind: kind.into(), frame, children, ..Node::default() };
    }
    let progress = kind::is_progress(n);
    let value = if kind::FIELDS.contains(&kind) {
        // An empty field shows its hint as its text.
        if n.showing_hint { String::new() } else { n.text.trim().to_owned() }
    } else if n.checkable {
        if n.checked || n.selected { "1" } else { "0" }.to_owned()
    } else if progress {
        // UiAutomator2 writes a progress bar's current value as its text ("93.0").
        n.text.trim().to_owned()
    } else {
        String::new()
    };
    let label = if progress { n.content_desc.trim().to_owned() } else { label(n) };
    // A layout's id is no text: a node without a label that does nothing has no name, so it is
    // not listed (spec 5.6 leaves out containers without text). An id still names whatever can be
    // tapped, scrolled, checked or typed into.
    let acts = n.clickable || n.scrollable || n.checkable || kind::FIELDS.contains(&kind);
    let name = if label.is_empty() && !acts { String::new() } else { name(&n.resource_id) };
    Node { kind: kind.into(), label, name, value, frame, children }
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

/// Whether `f` is an app window: at least [`FULL_SCREEN_SHARE`] of the screen's width and height.
fn covers_screen(f: Rect, screen: ScreenSize) -> bool {
    let w = (f.x + f.w).min(screen.width) - f.x.max(0.0);
    let h = (f.y + f.h).min(screen.height) - f.y.max(0.0);
    w >= screen.width * FULL_SCREEN_SHARE && h >= screen.height * FULL_SCREEN_SHARE
}
