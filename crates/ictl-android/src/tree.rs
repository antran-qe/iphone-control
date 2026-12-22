//! The UI tree of an Android device, as `ictl_ui` reads an iPhone's.
//!
//! UiAutomator2's `source` is uiautomator XML; with `enableMultiWindows` every window (status bar,
//! app, keyboard, dialog) is one root under `<hierarchy>`. [`parse_hierarchy`] reads it as it is.
//! [`to_source`] turns it into an [`ictl_ui::Source`] in the iOS vocabulary: kinds as WDA names
//! them (spec 5.6), frames in dp. [`to_tree`] then lets [`Tree::of`] work out, the same way as on
//! iOS, which elements are kept and what covers what.
//!
//! What covers what comes from the windows. Each window becomes one node under an
//! `Application` root. `Tree::of` draws a node that comes later in the tree on top of one that
//! comes earlier. The dump lists the windows top first (on API 36 the status bar, then the
//! keyboard, then the app it covers) and promises no order across kinds, so the windows are put in
//! stacking order here, bottom first, by geometry and role alone:
//!
//! 1. windows that cover the screen (the app, and whatever covers it);
//! 2. other windows that leave part of the screen free, popovers then dialogs;
//! 3. the system bars (SystemUI's status bar, navigation bar and heads-up notifications, and the
//!    navigation bar Launcher3 draws in its taskbar window on API 36);
//! 4. the keyboard.
//!
//! Within a group the order is the reverse of the dump. No window but the keyboard goes above the
//! bars, whatever it says it is: a dialog is laid out inside the bars' insets, and a heads-up
//! notification is drawn over it.
//!
//! The kind is the window's role for `Tree::of`:
//!
//! - the lowest window that covers the screen: `Window`, the app, whatever it says it is;
//! - the bars: `Toolbar`, with every text cleared, so they cover what is under them but list
//!   nothing (spec 5.6); `Tree::of` makes them floating blockers;
//! - a dialog: `Alert`, a modal overlay. A dialog is a window with an AlertDialog's ids, of a
//!   dialog package, or with a pane title; in a window that covers the screen only a pane title
//!   on a node the size of the window counts (a navigation drawer's is on part of it);
//! - any other window: `Popover`, a modal overlay. A window that covers the screen above the app
//!   is never a `Window`, which `Tree::of` never lets cover anything: listed over the app, it
//!   hides it, even when nothing says what it is (a dialog read before the app's window left the
//!   list, another app's overlay);
//! - the keyboard: `Keyboard`, a modal overlay.
//!
//! A window that takes up much of the screen is no blocker in `Tree::of` (it skips anything over
//! half the screen, which on iOS is a background). For a keyboard, popover or alert, that would
//! leave only its inner keys and buttons to cover the app, with gaps between them, so such a
//! window gets slabs that tile it, each small enough to block. A slab carries the window's package
//! as label and name: a blocked tap names it, and `Tree::of` does not list it.
//!
//! No window node has a name, or `Tree::of` would list the window, and a search for "shop" or
//! "latin" would find the app or the keyboard by its package. A keyboard, popover or alert is
//! still named by its package where it covers a tap: its first child is a tag, a node without
//! size that carries the package, and `Tree::of` names a blocker without text by the first text
//! under it. An alert has a label, its first text (its package when it has none), and is listed.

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
/// How far, in dp, the node with a pane title may be from the bounds of a window that covers the
/// screen for the title to mark the window as a dialog.
const PANE_SLOP: f64 = 4.0;
/// An overlay window that takes up this share of the screen or more is tiled with slabs.
const SLAB_FROM: f64 = 0.4;
/// The most of the screen one slab covers: below the half that `Tree::of` ignores.
const SLAB_MAX: f64 = 0.4;

/// The kind the tree gives an element of class `class` (full name) that has no text, by its class
/// and `password` flag alone: `TextField` or `SecureTextField` for an input field.
pub(crate) fn field_kind(class: &str, password: bool) -> &'static str {
    kind::of(&AndroidNode { class: class.to_string(), password, ..AndroidNode::default() })
}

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
/// one node per window in stacking order (see the module docs). Its `app_bundle` is the package
/// of the app window (the lowest that covers the screen), `None` when there is none: a tap from a
/// cached tree compares it with the app that has the focus now.
pub fn to_source(xml: &str, ctx: &MapCtx) -> Result<Source, String> {
    let screen = ctx.display.screen();
    // The dump is top first: reversed, each group is bottom first, and the sort is stable.
    let mut app_seen = false;
    let mut app_bundle = None;
    let mut windows: Vec<(Stack, Node)> = parse_hierarchy(xml)?
        .iter()
        .rev()
        .map(|w| {
            let (stack, kind) = match role(w, ctx) {
                Role::Bar => (Stack::Bars, Kind::Bar),
                Role::Keyboard => (Stack::Keyboard, Kind::Keyboard),
                Role::Covering { dialog } => {
                    // The lowest is the app whatever it says it is. One above it hides the app
                    // whatever it says it is: a dialog by its signals, else a popover.
                    let kind = if !app_seen {
                        app_bundle = Some(w.package.trim().to_owned()).filter(|p| !p.is_empty());
                        Kind::App
                    } else if dialog {
                        Kind::Alert
                    } else {
                        Kind::Popover
                    };
                    app_seen = true;
                    (Stack::Covering, kind)
                }
                Role::Overlay { dialog: true } => (Stack::Alert, Kind::Alert),
                Role::Overlay { dialog: false } => (Stack::Popover, Kind::Popover),
            };
            (stack, window(w, kind, ctx))
        })
        .collect();
    // Across groups the order is fixed. One case it gets wrong: an autocomplete list (a popover)
    // that an alert's text field opens goes under the alert, which then covers it.
    windows.sort_by_key(|(stack, _)| *stack);
    let app = Node {
        kind: "Application".into(),
        frame: Rect { x: 0.0, y: 0.0, w: screen.width, h: screen.height },
        children: windows.into_iter().map(|(_, n)| n).collect(),
        ..Node::default()
    };
    Ok(Source { roots: vec![app], app_bundle, ..Source::default() })
}

/// [`to_source`], then [`Tree::of`]. uiautomator gives coordinates in the current orientation,
/// so the tree needs no turning: `Portrait` leaves it as it is.
pub fn to_tree(xml: &str, ctx: &MapCtx) -> Result<Tree, String> {
    let view = View { screen: ctx.display.screen(), rotation: Some(Rotation::Portrait) };
    Ok(Tree::of(&to_source(xml, ctx)?, view))
}

/// Where a window stacks; declared bottom to top. Geometry and role decide it, never a dialog
/// signal, so a window that covers the screen stays under the popovers and dialogs that leave
/// part of it free, and every window but the keyboard stays under the bars.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Stack {
    Covering,
    Popover,
    Alert,
    Bars,
    Keyboard,
}

/// What a window is, from itself alone.
#[derive(Debug, Clone, Copy)]
enum Role {
    Bar,
    Keyboard,
    /// At least [`FULL_SCREEN_SHARE`] of the screen.
    Covering {
        dialog: bool,
    },
    /// Leaves part of the screen free.
    Overlay {
        dialog: bool,
    },
}

/// The kind a window's node has in the source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    App,
    Bar,
    Popover,
    Alert,
    Keyboard,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Kind::App => "Window",
            // `Tree::of` makes a `Toolbar` and what is in it floating blockers: they cover the
            // plain and scrolling elements of the windows under them, not the keyboard's keys.
            Kind::Bar => "Toolbar",
            Kind::Popover => "Popover",
            Kind::Alert => "Alert",
            Kind::Keyboard => "Keyboard",
        }
    }
}

fn role(root: &AndroidNode, ctx: &MapCtx) -> Role {
    let window = frame(root.bounds_px, ctx.display);
    let covers = covers_screen(window, ctx.display.screen());
    let dialog_ids =
        root.nodes().any(|n| n.resource_id.ends_with(":id/alertTitle") || n.resource_id == "android:id/button1");
    if (root.package == SYSTEM_UI && !dialog_ids) || (!covers && is_taskbar(root)) {
        return Role::Bar;
    }
    if ctx.ime_package == Some(root.package.as_str()) {
        return Role::Keyboard;
    }
    // A pane title marks a dialog in any language, Compose ones too, which have no ids. In a
    // window that covers the screen only on a node of the window's size: an app's own panes have
    // titles too (a navigation drawer, "Showing search suggestions" on a list in `keyboard-up`).
    let pane = root
        .nodes()
        .any(|n| !n.pane_title.trim().is_empty() && (!covers || same_frame(frame(n.bounds_px, ctx.display), window)));
    let dialog = dialog_ids || ctx.dialog_packages.contains(&root.package) || pane;
    if covers { Role::Covering { dialog } } else { Role::Overlay { dialog } }
}

/// One window as a node of `kind`, with the window's root under it.
fn window(root: &AndroidNode, kind: Kind, ctx: &MapCtx) -> Node {
    let screen = ctx.display.screen();
    let frame = frame(root.bounds_px, ctx.display);
    let system_ui = root.package == SYSTEM_UI;
    // In a bar every text is cleared; elsewhere only SystemUI's, except in its own dialogs.
    let text = match kind {
        Kind::Bar => Text::None,
        _ if system_ui => Text::All,
        _ => Text::NotSystemUi,
    };
    let package = root.package.trim();
    // An alert is labelled with its first text, as iOS labels it with its title: the title of an
    // AlertDialog, the question of a permission prompt. One without any text has only its package
    // to say what it is, in its note and when it covers a tap.
    let label = match kind {
        Kind::Alert => root
            .nodes()
            .filter(|n| text.keeps(n))
            .map(label)
            .find(|l| !l.is_empty())
            .unwrap_or_else(|| package.to_owned()),
        _ => String::new(),
    };
    // No window has a name: `Tree::of` would list it, and a search for a piece of its package
    // would find it. A keyboard, popover or alert still says what it is when it covers a tap, by
    // its tag and its slabs.
    let mut children = match kind {
        Kind::Keyboard | Kind::Popover | Kind::Alert => {
            tag(package).into_iter().chain(slabs(frame, screen, package)).collect()
        }
        Kind::App | Kind::Bar => Vec::new(),
    };
    children.push(node(root, ctx.display, text));
    Node { kind: kind.name().into(), label, name: String::new(), value: String::new(), frame, children }
}

/// A node that names its window and is nothing else: `Tree::of` names a blocker without text by
/// the first text under it, which is this, so a tap the window covers names the package (the
/// keyboard's own first text is a key or a button of its toolbar). It has no size, so it is not
/// on screen: never listed, never in the way.
fn tag(package: &str) -> Option<Node> {
    (!package.is_empty()).then(|| Node { kind: "Other".into(), label: package.to_owned(), ..Node::default() })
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

/// Whether `a` and `b` are the same rectangle, give or take [`PANE_SLOP`].
fn same_frame(a: Rect, b: Rect) -> bool {
    [(a.x, b.x), (a.y, b.y), (a.x + a.w, b.x + b.w), (a.y + a.h, b.y + b.h)]
        .iter()
        .all(|(p, q)| (p - q).abs() <= PANE_SLOP)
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
    let label = if progress { n.content_desc.trim().to_owned() } else { label(n) };
    let value = if kind::FIELDS.contains(&kind) {
        // An empty field shows its hint as its text.
        if n.showing_hint { String::new() } else { n.text.trim().to_owned() }
    } else if n.checkable {
        if n.checked || n.selected { "1" } else { "0" }.to_owned()
    } else if progress {
        // UiAutomator2 writes a progress bar's current value as its text ("93.0").
        n.text.trim().to_owned()
    } else if n.selected && !label.is_empty() {
        // A tab is no checkbox: Clock's bottom tabs are layouts that are never `checkable`, and
        // the one shown is `selected`. It reads as selected the way an iOS tab does. The layouts
        // inside it are selected too; without a label they stay unlisted. Other labelled views
        // that are `selected` read "1" as well (a marquee TextView, a selected list row), as
        // iOS gives a selected element its value.
        "1".to_owned()
    } else {
        String::new()
    };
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
