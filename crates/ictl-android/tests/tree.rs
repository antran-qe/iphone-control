//! uiautomator trees mapped onto `ictl_ui`, on real dumps.
//!
//! The fixtures in `fixtures/tree/` are UiAutomator2 `source` answers with `enableMultiWindows`
//! on emulator-5554 (API 36, Gboard). Each `.xml` has a `.json` beside it with the display and the
//! input method package at the time of the capture. `keyboard-first.xml` is `keyboard-up.xml`
//! with the keyboard window moved to the front of the dump; nothing else changed.
//! `navbar-three-button.xml` has 3-button navigation (drawn by Launcher3's taskbar window on API
//! 36), `keyboard-landscape.xml` a docked keyboard with the screen turned 90 degrees.
//!
//! The `pixel-*` fixtures come from a Pixel 8a (Android 16, gesture navigation, Gboard docked),
//! scrubbed: the account name is "Test User" and the notification icons say "App notification".
//!
//! `clock-tabs.xml` is Clock on its Timers tab (an emulator on API 36), with the carrier's name
//! replaced by "Carrier".

use ictl_android::display::Display;
use ictl_android::tree::{self, MapCtx};
use ictl_ui::{Element, Node, Selector, Source, TapPoint, Tree};
use serde_json::Value;

/// What C9's OEM profiles will own; enough for the emulator.
const DIALOG_PACKAGES: [&str; 3] =
    ["com.android.permissioncontroller", "com.google.android.permissioncontroller", "android"];
const IME: &str = "com.google.android.inputmethod.latin";
const SYSTEM_UI: &str = "com.android.systemui";
/// A row of the Settings search results that the floating keyboard hides completely.
const UNDER_KEYBOARD: &str = "Only download data on Wi-Fi";
const ALL: [&str; 14] = [
    "settings-home",
    "settings-list-scrolled",
    "keyboard-up",
    "keyboard-first",
    "permission-dialog",
    "app-alert",
    "chrome-page",
    "compose-app-info",
    "compose-dialog",
    "navbar-three-button",
    "keyboard-landscape",
    "pixel-settings-home",
    "pixel-keyboard-up",
    "clock-tabs",
];
/// A row of App info scrolled behind the 3-button navigation bar.
const BEHIND_NAV_BAR: &str = "Remove permissions, delete temporary files, stop notifications, and archive the app";

struct Fixture {
    xml: String,
    display: Display,
    ime: Option<String>,
}

fn fixture(name: &str) -> Fixture {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/tree");
    let read = |ext: &str| {
        let path = dir.join(format!("{name}.{ext}"));
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
    };
    let meta: Value = serde_json::from_str(&read("json")).unwrap();
    let d = &meta["display"];
    let display = Display::parse(
        d["wm_size"].as_str().unwrap(),
        d["wm_density"].as_str().unwrap(),
        u16::try_from(d["rotation"].as_u64().unwrap()).unwrap(),
    )
    .unwrap();
    Fixture { xml: read("xml"), display, ime: meta["ime_package"].as_str().map(str::to_owned) }
}

fn dialog_packages() -> Vec<String> {
    DIALOG_PACKAGES.iter().map(|p| p.to_string()).collect()
}

/// The 1080x2424 px, 420 dpi screen of the emulator, for trees written in the test.
fn emulator() -> Display {
    Display::parse("Physical size: 1080x2424", "Physical density: 420", 0).unwrap()
}

fn source_of(xml: &str, display: &Display, ime: Option<&str>) -> Source {
    let dialogs = dialog_packages();
    tree::to_source(xml, &MapCtx { display, ime_package: ime, dialog_packages: &dialogs }).unwrap()
}

fn tree_of(xml: &str, display: &Display, ime: Option<&str>) -> Tree {
    let dialogs = dialog_packages();
    tree::to_tree(xml, &MapCtx { display, ime_package: ime, dialog_packages: &dialogs }).unwrap()
}

fn fixture_source(name: &str) -> Source {
    let f = fixture(name);
    source_of(&f.xml, &f.display, f.ime.as_deref())
}

fn fixture_tree(name: &str) -> Tree {
    let f = fixture(name);
    tree_of(&f.xml, &f.display, f.ime.as_deref())
}

/// The kinds of the windows, in the order the source lists them.
fn window_kinds(source: &Source) -> Vec<&str> {
    assert_eq!(source.roots.len(), 1, "one Application root");
    assert_eq!(source.roots[0].kind, "Application");
    source.roots[0].children.iter().map(|w| w.kind.as_str()).collect()
}

fn node_named<'a>(source: &'a Source, name: &str) -> &'a Node {
    source.nodes().find(|n| n.name == name).unwrap_or_else(|| panic!("no node named {name:?}"))
}

fn node_labelled<'a>(source: &'a Source, label: &str) -> Vec<&'a Node> {
    source.nodes().filter(|n| n.label == label).collect()
}

fn only<'a>(tree: &'a Tree, text: &str) -> &'a Element {
    let found = ictl_ui::find(&tree.elements, text);
    assert_eq!(found.len(), 1, "{text:?}: {found:?}");
    found[0]
}

/// One window in a written tree: `[l,t][r,b]` bounds and the nodes inside.
fn window(package: &str, bounds: &str, inner: &str) -> String {
    format!(
        r#"<android.widget.FrameLayout index="0" package="{package}" class="android.widget.FrameLayout" text="" bounds="{bounds}">{inner}</android.widget.FrameLayout>"#
    )
}

fn hierarchy(windows: &[String]) -> String {
    format!(
        "<?xml version='1.0' encoding='UTF-8' standalone='yes' ?>\r\n<hierarchy index=\"0\" class=\"hierarchy\" rotation=\"0\" width=\"1080\" height=\"2424\">{}</hierarchy>",
        windows.concat()
    )
}

/// A dump cut into its windows: the lines before the first window, one block of lines per window
/// (each starts at a line indented by two spaces), and the lines after the last one.
struct Windows<'a> {
    head: Vec<&'a str>,
    blocks: Vec<Vec<&'a str>>,
    tail: Vec<&'a str>,
}

impl<'a> Windows<'a> {
    fn split(xml: &'a str) -> Self {
        let lines: Vec<&str> = xml.split("\r\n").collect();
        let starts: Vec<usize> =
            (0..lines.len()).filter(|&i| lines[i].starts_with("  <") && !lines[i].starts_with("  </")).collect();
        let end = lines.iter().rposition(|l| l.starts_with("  </")).unwrap() + 1;
        let blocks = starts
            .iter()
            .enumerate()
            .map(|(k, &s)| lines[s..starts.get(k + 1).copied().unwrap_or(end)].to_vec())
            .collect();
        Windows { head: lines[..starts[0]].to_vec(), blocks, tail: lines[end..].to_vec() }
    }

    /// The index of the window of `package`.
    fn position(&self, package: &str) -> usize {
        let marker = format!("package=\"{package}\"");
        self.blocks.iter().position(|b| b[0].contains(&marker)).unwrap()
    }

    fn join(&self) -> String {
        let blocks: Vec<&str> = self.blocks.iter().flatten().copied().collect();
        [self.head.as_slice(), &blocks, &self.tail].concat().join("\r\n")
    }
}

/// `keyboard-up.xml` with the keyboard window moved to the end of the dump: the order a reader
/// would expect if the dump listed windows bottom to top.
fn keyboard_last(xml: &str) -> String {
    let mut windows = Windows::split(xml);
    let ime = windows.position(IME);
    let moved = windows.blocks.remove(ime);
    windows.blocks.push(moved);
    windows.join()
}

/// Every text and id of the system bars' windows in a dump: SystemUI's, and Launcher3's taskbar.
fn bar_texts(xml: &str) -> Vec<String> {
    let raw = tree::parse_hierarchy(xml).unwrap();
    let bar = |w: &&tree::AndroidNode| {
        w.package == SYSTEM_UI || w.nodes().any(|n| n.resource_id.ends_with(":id/taskbar_container"))
    };
    let mut said = Vec::new();
    for n in raw.iter().filter(bar).flat_map(|w| w.nodes()) {
        let id = n.resource_id.split_once(":id/").map_or("", |(_, id)| id);
        said.extend(
            [n.text.trim(), n.content_desc.trim(), id].into_iter().filter(|s| !s.is_empty()).map(str::to_owned),
        );
    }
    said
}

fn assert_no_bar_text(name: &str, said: &[String], tree: &Tree) {
    for e in &tree.elements {
        for s in [&e.label, &e.name, &e.value] {
            assert!(!said.contains(s), "{name}: {} comes from a system bar", e.describe());
        }
    }
}

#[test]
fn systemui_bars_are_dropped() {
    let f = fixture("settings-home");
    let said = bar_texts(&f.xml);
    assert!(said.iter().any(|s| s == "Battery 100 percent."), "the dump has a status bar: {said:?}");

    let source = source_of(&f.xml, &f.display, f.ime.as_deref());
    assert_eq!(window_kinds(&source), ["Window", "Toolbar"], "the status bar stays, as a bar");
    let bar = &source.roots[0].children[1];
    assert!(bar.nodes().all(|n| n.label.is_empty() && n.name.is_empty() && n.value.is_empty()), "{bar:?}");
    assert!(bar.nodes().count() > 10, "its nodes keep their frames");
    let tree = tree_of(&f.xml, &f.display, f.ime.as_deref());
    assert_no_bar_text("settings-home", &said, &tree);
    assert!(!ictl_ui::find(&tree.elements, "Network & internet").is_empty());
}

#[test]
fn nothing_from_a_system_bar_is_listed() {
    for name in ALL {
        let f = fixture(name);
        assert_no_bar_text(name, &bar_texts(&f.xml), &tree_of(&f.xml, &f.display, f.ime.as_deref()));
    }
}

/// The top of the 3-button navigation bar in `navbar-three-button`, in dp.
const NAV_TOP: f64 = 2298.0 / 2.625;

/// A tap on `text` does not land on the navigation bar.
fn assert_not_under_nav_bar(tree: &Tree, text: &str) {
    let tap = tree.tap_point(only(tree, text));
    match &tap {
        TapPoint::Covered { .. } => {}
        TapPoint::Moved { at, .. } => assert!(at.1 < NAV_TOP, "{text}: {tap:?}"),
        TapPoint::Center(_) => panic!("{text}: the tap would press a navigation button: {tap:?}"),
    }
}

/// `xml` with `window` listed first, that is on top.
fn with_top_window(xml: &str, window: &str) -> String {
    let at = xml.find("<hierarchy").and_then(|i| xml[i..].find('>').map(|j| i + j + 1)).unwrap();
    format!("{}{window}{}", &xml[..at], &xml[at..])
}

/// `navbar-three-button` with its Settings window turned into a permission manager screen.
fn permission_screen(xml: &str) -> String {
    xml.replace(r#"package="com.android.settings""#, r#"package="com.google.android.permissioncontroller""#)
}

#[test]
fn navigation_bar_covers_the_row_behind_it() {
    let f = fixture("navbar-three-button");
    let said = bar_texts(&f.xml);
    for button in ["Back", "Home", "Recents"] {
        assert!(said.iter().any(|s| s == button), "{button}: {said:?}");
    }
    let source = source_of(&f.xml, &f.display, f.ime.as_deref());
    assert_eq!(window_kinds(&source), ["Window", "Toolbar", "Toolbar"], "app, then status bar and taskbar");
    let tree = tree_of(&f.xml, &f.display, f.ime.as_deref());
    assert!(only(&tree, BEHIND_NAV_BAR).in_scroll());
    assert_not_under_nav_bar(&tree, BEHIND_NAV_BAR);
    // A row well above the bar is not in its way. (`Tree::of` widens a bar in the lower part of
    // the screen by 24 points, as iOS's glass bars take taps that far out: the row right above the
    // bar, "Manage app if unused", is tapped at its upper part.)
    assert!(matches!(tree.tap_point(only(&tree, "Unused app settings")), TapPoint::Center(_)));
}

#[test]
fn a_systemui_dialog_is_kept_and_its_nodes_elsewhere_are_not() {
    let display = emulator();
    let xml = hierarchy(&[
        window(
            "com.example.app",
            "[0,0][1080,2424]",
            r#"<android.widget.TextView package="com.example.app" class="android.widget.TextView" text="Hello" bounds="[0,300][500,400]" />
               <android.widget.TextView package="com.android.systemui" class="android.widget.TextView" text="Injected" bounds="[0,500][500,600]" />"#,
        ),
        window(
            SYSTEM_UI,
            "[100,800][980,1600]",
            r#"<android.widget.TextView package="com.android.systemui" class="android.widget.TextView" text="Allow USB debugging?" resource-id="android:id/alertTitle" bounds="[150,850][930,950]" />
               <android.widget.Button package="com.android.systemui" class="android.widget.Button" text="Allow" resource-id="android:id/button1" bounds="[700,1400][930,1550]" />"#,
        ),
        window(
            SYSTEM_UI,
            "[0,0][1080,142]",
            r#"<android.widget.TextView package="com.android.systemui" class="android.widget.TextView" text="3:03" bounds="[50,40][150,100]" />"#,
        ),
    ]);
    let source = source_of(&xml, &display, Some(IME));
    assert_eq!(window_kinds(&source), ["Window", "Alert", "Toolbar"]);
    assert!(node_labelled(&source, "Injected").is_empty());
    assert!(node_labelled(&source, "3:03").is_empty());
    assert!(source.nodes().any(|n| n.frame.y == 500.0 / 2.625), "a SystemUI node keeps its frame");
    let tree = tree_of(&xml, &display, Some(IME));
    assert_eq!(tree.alert().map(|a| a.label.as_str()), Some("Allow USB debugging?"));
}

#[test]
fn kinds_are_normalized() {
    let source = fixture_source("keyboard-up");
    let field = node_named(&source, "open_search_view_edit_text");
    assert_eq!((field.kind.as_str(), field.value.as_str()), ("TextField", "on"));
    let text = node_labelled(&source, UNDER_KEYBOARD);
    assert_eq!(text.len(), 1);
    assert_eq!(text[0].kind, "StaticText");
    assert_eq!(text[0].name, "title", "`android:id/` is not part of the name");
    let switch: Vec<_> =
        node_labelled(&source, "Notification dot on app icon").into_iter().filter(|n| n.kind == "Switch").collect();
    assert_eq!(switch.len(), 1);
    assert_eq!(switch[0].value, "1", "the switch is on");
    assert_eq!(node_named(&source, "list_results").kind, "ScrollView", "a RecyclerView");
    // Keys of the keyboard: a clickable FrameLayout described by its letter.
    assert!(node_labelled(&source, "q").iter().any(|n| n.kind == "Button"));
}

/// Clock's bottom tabs are layouts that are never `checkable`: the one shown is `selected` (and
/// not clickable), the others are not. Like iOS, the selected tab reads `value="1"`; the others
/// keep no value, and kinds and labels stay as they were.
#[test]
fn a_selected_tab_reads_as_value_one() {
    let source = fixture_source("clock-tabs");
    let tab = |id: &str| {
        let n = node_named(&source, id);
        (n.kind.as_str(), n.label.as_str(), n.value.as_str())
    };
    assert_eq!(tab("tab_menu_timer"), ("StaticText", "Timers", "1"));
    for (id, label) in
        [("tab_menu_alarm", "Alarms"), ("tab_menu_clock", "World Clock"), ("tab_menu_stopwatch", "Stopwatch")]
    {
        assert_eq!(tab(id), ("Button", label, ""), "{id}");
    }
    let tree = fixture_tree("clock-tabs");
    let selected: Vec<_> = tree.elements.iter().filter(|e| e.value == "1").map(|e| e.label.as_str()).collect();
    assert!(selected.iter().all(|l| *l == "Timers"), "only the Timers tab is selected: {selected:?}");
    assert!(!selected.is_empty());
}

#[test]
fn kinds_follow_the_table() {
    let node = |class: &str, attrs: &str| {
        format!(r#"<{class} package="com.example.app" class="{class}" bounds="[0,300][500,400]" {attrs} />"#)
    };
    let xml = hierarchy(&[window(
        "com.example.app",
        "[0,0][1080,2424]",
        &[
            node("android.widget.Button", r#"text="b1" resource-id="com.example.app:id/b1""#),
            node("android.widget.ImageButton", r#"content-desc="b2""#),
            node("android.widget.TextView", r#"text="t1""#),
            node("android.widget.EditText", r#"text="typed" resource-id="com.example.app:id/f1""#),
            node("android.widget.AutoCompleteTextView", r#"text="auto" resource-id="com.example.app:id/f2""#),
            node("android.widget.EditText", r#"text="••••" password="true" resource-id="com.example.app:id/f3""#),
            node("android.widget.CheckBox", r#"text="c1" checkable="true" checked="false""#),
            node("android.widget.Switch", r#"text="s1" checkable="true" checked="false""#),
            node("android.widget.ToggleButton", r#"text="s2" checkable="true" checked="true""#),
            node("android.widget.CheckBox", r#"text="c2" checkable="true" selected="true""#),
            node("android.widget.EditText", r#"text="Hint" showing-hint="true" resource-id="com.example.app:id/f4""#),
            node("android.widget.ProgressBar", r#"text="93.0" resource-id="com.example.app:id/p1""#),
            node("android.widget.ImageView", r#"content-desc="i1""#),
            node(
                "androidx.recyclerview.widget.RecyclerView",
                r#"resource-id="com.example.app:id/r1" scrollable="true""#,
            ),
            node("android.widget.ListView", r#"content-desc="r2""#),
            node("android.widget.ScrollView", r#"content-desc="r3""#),
            node("android.webkit.WebView", r#"text="w1" scrollable="true""#),
            node("android.widget.LinearLayout", r#"resource-id="com.example.app:id/l1" scrollable="true""#),
            node("android.view.View", r#"content-desc="v1" clickable="true""#),
            node("android.view.View", r#"text="v2""#),
            node("android.view.View", r#"text="v3" checkable="true" checked="true""#),
            node("android.view.View", r#"resource-id="com.example.app:id/v4" clickable="true""#),
            node("android.widget.FrameLayout", r#"resource-id="com.example.app:id/frame""#),
        ]
        .concat(),
    )]);
    let source = source_of(&xml, &emulator(), Some(IME));
    // The dump does not tell a spinner from a determinate bar (both `text="0.0"`, storage at
    // `"93.0"`), so a progress bar is no `ActivityIndicator`: a storage bar would keep the screen
    // loading.
    assert!(!tree_of(&xml, &emulator(), Some(IME)).loading, "a progress bar is not loading");
    let kind = |text: &str| {
        let by_label = node_labelled(&source, text);
        let n = if by_label.is_empty() { node_named(&source, text) } else { by_label[0] };
        (n.kind.as_str(), n.value.as_str())
    };
    assert_eq!(kind("b1"), ("Button", ""));
    assert_eq!(node_labelled(&source, "b1")[0].name, "b1");
    assert_eq!(kind("b2"), ("Button", ""));
    assert_eq!(kind("t1"), ("StaticText", ""));
    assert_eq!(kind("f1"), ("TextField", "typed"));
    assert_eq!(kind("f2"), ("TextField", "auto"));
    assert_eq!(kind("f3"), ("SecureTextField", "••••"));
    assert_eq!(kind("c1"), ("CheckBox", "0"));
    assert_eq!(kind("s1"), ("Switch", "0"));
    assert_eq!(kind("s2"), ("Switch", "1"));
    assert_eq!(kind("c2"), ("CheckBox", "1"), "selected counts as on");
    assert_eq!(kind("f4"), ("TextField", ""), "a hint is not a value");
    assert_eq!(node_named(&source, "f4").label, "Hint");
    assert_eq!(source.nodes().filter(|n| n.kind == "ActivityIndicator").count(), 0, "a ProgressBar");
    let p1 = source.nodes().find(|n| n.value == "93.0").expect("the progress bar keeps its value");
    assert_eq!((p1.kind.as_str(), p1.label.as_str()), ("Other", ""), "its value is no label");
    assert_eq!(kind("i1"), ("Image", ""));
    assert_eq!(kind("r1"), ("ScrollView", ""));
    assert_eq!(kind("r2"), ("ScrollView", ""));
    assert_eq!(kind("r3"), ("ScrollView", ""));
    assert_eq!(kind("w1"), ("WebView", ""), "a WebView stays one when it scrolls");
    assert_eq!(kind("l1"), ("ScrollView", ""), "anything that scrolls is a scroll area");
    assert_eq!(kind("v1"), ("Button", ""), "clickable with text and no telling class");
    assert_eq!(kind("v2"), ("StaticText", ""));
    assert_eq!(kind("v3"), ("CheckBox", "1"));
    assert_eq!(kind("v4"), ("Other", ""), "clickable without text: named by its id");
    assert!(source.nodes().all(|n| n.name != "frame"), "a layout that does nothing has no name");
}

#[test]
fn frames_are_dp() {
    let display = emulator();
    assert_eq!(display.scale(), 2.625);
    let xml = hierarchy(&[window(
        "com.example.app",
        "[0,0][1080,2424]",
        r#"<android.widget.TextView package="com.example.app" class="android.widget.TextView" text="Row" bounds="[0,210][1080,378]" />"#,
    )]);
    let source = source_of(&xml, &display, None);
    let f = node_labelled(&source, "Row")[0].frame;
    for (got, want) in [(f.x, 0.0), (f.y, 80.0), (f.w, 411.43), (f.h, 64.0)] {
        assert!((got - want).abs() < 0.01, "{f:?}");
    }
    let app = &source.roots[0];
    let screen = display.screen();
    assert_eq!((app.frame.w, app.frame.h), (screen.width, screen.height), "the Application is the screen");
    let window = &app.children[0];
    assert_eq!((window.frame.w, window.frame.h), (screen.width, screen.height), "a window has its bounds");
}

#[test]
fn button_under_keyboard_is_covered() {
    let tree = fixture_tree("keyboard-up");
    match tree.tap_point(only(&tree, UNDER_KEYBOARD)) {
        // The keyboard is named by its package where it covers a tap (cut short to 20 characters).
        TapPoint::Covered { by } => assert!(by.starts_with("com.google.android.i"), "{by}"),
        other => panic!("{other:?}"),
    }
    // Above the keyboard nothing is in the way.
    assert!(matches!(tree.tap_point(only(&tree, "On-body detection")), TapPoint::Center(_)));
}

/// A window is no element: a search for a piece of its package would find it, and a tap by name
/// would press the middle of the window.
#[test]
fn no_element_is_named_by_a_package() {
    for name in ALL {
        let f = fixture(name);
        let packages: Vec<String> =
            tree::parse_hierarchy(&f.xml).unwrap().iter().map(|w| w.package.trim().to_owned()).collect();
        for e in &tree_of(&f.xml, &f.display, f.ime.as_deref()).elements {
            for s in [&e.label, &e.name, &e.value] {
                assert!(!packages.contains(s), "{name}: {} is named by a package", e.describe());
            }
        }
    }
}

#[test]
fn an_app_window_that_stops_above_the_navigation_bar_is_not_found_by_its_package() {
    // Not the whole screen, so `Tree::of` would list the window if it had a name.
    let xml = hierarchy(&[window(
        "com.example.shop",
        "[0,0][1080,2290]",
        r#"<android.widget.Button package="com.example.shop" class="android.widget.Button" text="Shop now" bounds="[100,1000][980,1100]" />"#,
    )]);
    let tree = tree_of(&xml, &emulator(), Some(IME));
    let found = ictl_ui::find_matching(&tree.elements, Selector::text("shop"));
    assert_eq!(found.iter().map(|e| e.describe_text()).collect::<Vec<_>>(), [r#"Button "Shop now""#]);
    assert!(matches!(tree.tap_point(found[0]), TapPoint::Center(_)));
    assert_eq!(ictl_ui::find_shown(&tree.elements, "shop").len(), 1, "a wait for it sees the button only");
}

#[test]
fn the_keyboard_is_not_found_by_its_package_and_still_names_what_it_covers() {
    let tree = fixture_tree("keyboard-up");
    for part in ["latin", "inputmethod", IME] {
        let found = ictl_ui::find_matching(&tree.elements, Selector::text(part));
        assert!(found.is_empty(), "{part}: {:?}", found.iter().map(|e| e.describe()).collect::<Vec<_>>());
    }
    match tree.tap_point(only(&tree, UNDER_KEYBOARD)) {
        TapPoint::Covered { by } => assert!(by.starts_with("com.google.android.i"), "{by}"),
        other => panic!("{other:?}"),
    }
}

/// A button of the app at `[300,1000][780,1100]`, under `over`, listed on top.
fn app_under(over: String) -> String {
    hierarchy(&[
        over,
        window(
            "com.example.app",
            "[0,0][1080,2424]",
            r#"<android.widget.Button package="com.example.app" class="android.widget.Button" text="Under" bounds="[300,1000][780,1100]" />"#,
        ),
    ])
}

fn covered_by(tree: &Tree, text: &str) -> String {
    match tree.tap_point(only(tree, text)) {
        TapPoint::Covered { by } => by,
        other => panic!("{text}: {other:?}"),
    }
}

#[test]
fn a_small_window_over_the_app_is_named_by_its_package_without_being_listed() {
    // A floating keyboard, too small for slabs, whose first text is a key.
    let keys = r#"<android.widget.FrameLayout package="com.google.android.inputmethod.latin" class="android.widget.FrameLayout" content-desc="q" clickable="true" bounds="[200,900][300,960]" />"#;
    let xml = app_under(window(IME, "[200,900][880,1200]", keys));
    let source = source_of(&xml, &emulator(), Some(IME));
    assert_eq!(window_kinds(&source), ["Window", "Keyboard"]);
    let tree = tree_of(&xml, &emulator(), Some(IME));
    assert!(covered_by(&tree, "Under").starts_with("com.google.android.i"), "not by its first key");
    assert!(ictl_ui::find(&tree.elements, "latin").is_empty());

    // A popover of a package without a dot (no dialog package here): named all the same.
    let menu = r#"<android.widget.TextView package="android" class="android.widget.TextView" text="Choose" bounds="[200,900][880,960]" />"#;
    let xml = app_under(window("android", "[200,900][880,1200]", menu));
    let display = emulator();
    let ctx = MapCtx { display: &display, ime_package: Some(IME), dialog_packages: &[] };
    assert_eq!(window_kinds(&tree::to_source(&xml, &ctx).unwrap()), ["Window", "Popover"]);
    let tree = tree::to_tree(&xml, &ctx).unwrap();
    assert_eq!(covered_by(&tree, "Under"), "android");
    assert!(ictl_ui::find(&tree.elements, "android").is_empty(), "{:?}", tree.elements);
    assert!(matches!(tree.tap_point(only(&tree, "Choose")), TapPoint::Center(_)));
}

#[test]
fn an_alert_without_text_is_named_by_its_package() {
    // Nothing else says what it is: the note and a blocked tap name the package.
    const PERMISSIONS: &str = "com.google.android.permissioncontroller";
    let image = r#"<android.widget.ImageView package="com.google.android.permissioncontroller" class="android.widget.ImageView" bounds="[250,950][830,1150]" />"#;
    let xml = app_under(window(PERMISSIONS, "[200,900][880,1200]", image));
    let tree = tree_of(&xml, &emulator(), Some(IME));
    let alert = tree.alert().expect("an alert");
    assert_eq!((alert.label.as_str(), alert.name.as_str()), (PERMISSIONS, ""));
    assert!(ictl_behavior::notes::alert_note(&tree).contains(PERMISSIONS));
    assert!(covered_by(&tree, "Under").starts_with("com.google.android.p"));
}

#[test]
fn keyboard_listed_first_still_covers() {
    for (name, xml) in [
        ("keyboard-up", fixture("keyboard-up").xml),
        ("keyboard-first", fixture("keyboard-first").xml),
        ("keyboard last", keyboard_last(&fixture("keyboard-up").xml)),
    ] {
        let f = fixture("keyboard-up");
        let source = source_of(&xml, &f.display, Some(IME));
        assert_eq!(window_kinds(&source), ["Window", "Toolbar", "Keyboard"], "{name}");
        let tree = tree_of(&xml, &f.display, Some(IME));
        let tap = tree.tap_point(only(&tree, UNDER_KEYBOARD));
        assert!(matches!(tap, TapPoint::Covered { .. }), "{name}: {tap:?}");
    }
    let raw = tree::parse_hierarchy(&fixture("keyboard-first").xml).unwrap();
    assert_eq!(raw[0].package, IME, "the keyboard comes first in the dump");
}

#[test]
fn windows_stack_app_popover_alert_bars_keyboard() {
    // Listed top first, as the device does within a kind.
    let xml = hierarchy(&[
        window(IME, "[0,1541][1080,2424]", ""),
        window("com.google.android.permissioncontroller", "[28,757][1052,1745]", ""),
        window("com.example.app", "[0,900][1080,1300]", ""),
        window(SYSTEM_UI, "[0,0][1080,142]", ""),
        window("com.example.app", "[0,0][1080,2424]", ""),
        window("com.example.other", "[0,100][500,400]", ""),
        window("com.example.app", "[0,0][1080,2290]", ""),
        window("com.example.app", "[0,0][900,2424]", ""),
    ]);
    let source = source_of(&xml, &emulator(), Some(IME));
    assert_eq!(
        window_kinds(&source),
        ["Window", "Popover", "Popover", "Popover", "Popover", "Alert", "Toolbar", "Keyboard"]
    );
    let px = |f: f64| (f * 2.625).round();
    let tops: Vec<f64> = source.roots[0].children.iter().map(|w| px(w.frame.y)).collect();
    assert_eq!(tops, [0.0, 0.0, 0.0, 100.0, 900.0, 757.0, 0.0, 1541.0], "within a kind, the reverse of the dump");
    let sizes: Vec<(f64, f64)> = source.roots[0].children.iter().map(|w| (px(w.frame.w), px(w.frame.h))).collect();
    assert_eq!(
        sizes[..2],
        [(1080.0, 2290.0), (1080.0, 2424.0)],
        "a window that stops at a bar is the app, one that covers the screen above it stacks with it"
    );
    assert_eq!(sizes[2], (900.0, 2424.0), "a window narrower than 85% of the screen is not the app");
}

#[test]
fn alert_listed_before_the_app_still_covers() {
    let xml = hierarchy(&[
        window(
            "com.example.app",
            "[100,800][980,1600]",
            r#"<android.widget.TextView package="com.example.app" class="android.widget.TextView" text="Delete?" resource-id="android:id/alertTitle" bounds="[150,850][930,950]" />"#,
        ),
        window(
            "com.example.app",
            "[0,0][1080,2424]",
            r#"<android.widget.Button package="com.example.app" class="android.widget.Button" text="Under" bounds="[200,1000][800,1100]" />"#,
        ),
    ]);
    let tree = tree_of(&xml, &emulator(), Some(IME));
    assert!(matches!(tree.tap_point(only(&tree, "Under")), TapPoint::Covered { .. }));
    assert_eq!(tree.alert().map(|a| a.label.as_str()), Some("Delete?"));
}

/// The slabs of a window node: the `Other` nodes under it that hold nothing and have a size (its
/// tag has none).
fn slabs(window: &Node) -> Vec<&Node> {
    window
        .children
        .iter()
        .filter(|c| c.kind == "Other" && c.children.is_empty() && c.frame.w * c.frame.h > 0.0)
        .collect()
}

#[test]
fn a_large_alert_blocks_between_its_buttons() {
    const PERMISSIONS: &str = "com.google.android.permissioncontroller";
    // An alert over 78% of the screen, with one button at its foot: the app's button lies under
    // the alert's empty middle.
    let xml = hierarchy(&[
        window(
            "com.google.android.permissioncontroller",
            "[0,300][1080,2200]",
            r#"<android.widget.TextView package="com.google.android.permissioncontroller" class="android.widget.TextView" text="Allow?" bounds="[100,350][980,450]" />
               <android.widget.Button package="com.google.android.permissioncontroller" class="android.widget.Button" text="Allow" bounds="[100,2000][980,2150]" />"#,
        ),
        window(
            "com.example.app",
            "[0,0][1080,2424]",
            r#"<android.widget.Button package="com.example.app" class="android.widget.Button" text="Under" bounds="[100,1000][980,1100]" />"#,
        ),
    ]);
    let source = source_of(&xml, &emulator(), Some(IME));
    let alert = &source.roots[0].children[1];
    let slabs = slabs(alert);
    assert_eq!(slabs.len(), 2, "{:?}", alert.children);
    let screen = emulator().screen();
    for s in &slabs {
        assert!(s.frame.w * s.frame.h < screen.width * screen.height * 0.5);
        assert_eq!((s.label.as_str(), s.name.as_str()), (PERMISSIONS, PERMISSIONS), "named by the package");
    }
    let tree = tree_of(&xml, &emulator(), Some(IME));
    assert!(!tree.elements.iter().any(|e| e.label == PERMISSIONS), "a slab is not listed");
    match tree.tap_point(only(&tree, "Under")) {
        TapPoint::Covered { by, .. } => assert!(by.starts_with("com.google.android.p"), "{by}"),
        tap => panic!("{tap:?}"),
    }
    assert!(matches!(tree.tap_point(only(&tree, "Allow")), TapPoint::Center(_)), "its own button is free");
}

#[test]
fn a_tall_alert_is_an_alert() {
    // An AlertDialog with a long list, 87% of the screen tall: as tall as an app window, and
    // still a dialog by its ids.
    let xml = hierarchy(&[
        window(
            "com.example.app",
            "[28,150][1052,2260]",
            r#"<android.widget.TextView package="com.example.app" class="android.widget.TextView" text="Choose one" resource-id="com.example.app:id/alertTitle" bounds="[80,200][1000,300]" />
               <android.widget.Button package="com.example.app" class="android.widget.Button" text="OK" resource-id="android:id/button1" bounds="[800,2120][1000,2240]" />"#,
        ),
        window(
            "com.example.app",
            "[0,0][1080,2424]",
            r#"<android.widget.Button package="com.example.app" class="android.widget.Button" text="Under" bounds="[100,1000][980,1100]" />"#,
        ),
    ]);
    let source = source_of(&xml, &emulator(), Some(IME));
    assert_eq!(window_kinds(&source), ["Window", "Alert"]);
    let tree = tree_of(&xml, &emulator(), Some(IME));
    assert_eq!(tree.alert().map(|a| a.label.as_str()), Some("Choose one"));
    assert!(matches!(tree.tap_point(only(&tree, "Under")), TapPoint::Covered { .. }));
}

#[test]
fn a_tall_window_with_a_pane_title_at_its_root_is_an_alert() {
    let xml = hierarchy(&[
        window(
            "com.example.app",
            "[28,150][1052,2260]",
            r#"<android.view.View package="com.example.app" class="android.view.View" text="" pane-title="Dialog" bounds="[28,150][1052,2260]"><android.widget.TextView package="com.example.app" class="android.widget.TextView" text="Pick a date" bounds="[80,200][1000,300]" /></android.view.View>"#,
        ),
        window("com.example.app", "[0,0][1080,2424]", ""),
    ]);
    assert_eq!(window_kinds(&source_of(&xml, &emulator(), Some(IME))), ["Window", "Alert"]);
}

#[test]
fn a_full_screen_window_of_a_dialog_package_shows_no_alert() {
    // The permission manager's own screens are full-screen windows of a dialog package.
    let xml = hierarchy(&[
        window(SYSTEM_UI, "[0,0][1080,142]", ""),
        window(
            "com.google.android.permissioncontroller",
            "[0,0][1080,2424]",
            r#"<android.widget.TextView package="com.google.android.permissioncontroller" class="android.widget.TextView" text="App permissions" bounds="[100,300][980,400]" />
               <android.widget.Button package="com.google.android.permissioncontroller" class="android.widget.Button" text="Behind the status bar" bounds="[100,20][980,130]" />"#,
        ),
    ]);
    let source = source_of(&xml, &emulator(), Some(IME));
    assert_eq!(window_kinds(&source), ["Window", "Toolbar"], "the app, under the status bar");
    let tree = tree_of(&xml, &emulator(), Some(IME));
    assert!(tree.alert().is_none(), "{:?}", tree.alert());
    assert!(matches!(tree.tap_point(only(&tree, "App permissions")), TapPoint::Center(_)));
    assert!(!matches!(tree.tap_point(only(&tree, "Behind the status bar")), TapPoint::Center(_)));
}

#[test]
fn a_permission_manager_screen_stays_under_the_navigation_bar() {
    let f = fixture("navbar-three-button");
    let xml = permission_screen(&f.xml);
    assert_eq!(window_kinds(&source_of(&xml, &f.display, f.ime.as_deref())), ["Window", "Toolbar", "Toolbar"]);
    let tree = tree_of(&xml, &f.display, f.ime.as_deref());
    assert!(tree.alert().is_none(), "{:?}", tree.alert());
    assert_not_under_nav_bar(&tree, BEHIND_NAV_BAR);
}

#[test]
fn a_permission_manager_screen_that_stops_at_the_navigation_bar_is_no_alert() {
    // Before API 35 apps are not edge to edge: the window ends where the navigation bar starts.
    let f = fixture("navbar-three-button");
    let settings_window = r#"bounds="[0,0][1080,2424]""#;
    assert!(f.xml.contains(settings_window));
    let xml = permission_screen(&f.xml).replacen(settings_window, r#"bounds="[0,0][1080,2298]""#, 1);
    assert_eq!(window_kinds(&source_of(&xml, &f.display, f.ime.as_deref())), ["Window", "Toolbar", "Toolbar"]);
    let tree = tree_of(&xml, &f.display, f.ime.as_deref());
    assert!(tree.alert().is_none(), "{:?}", tree.alert());
    assert_not_under_nav_bar(&tree, BEHIND_NAV_BAR);
}

/// `xml` with `title` as the pane title of the first Compose `View` with `bounds`.
fn with_pane_title(xml: &str, bounds: &str, title: &str) -> String {
    let bounds = format!(r#"bounds="{bounds}""#);
    let at = xml
        .match_indices("<android.view.View ")
        .map(|(i, _)| i + xml[i..].find('>').unwrap())
        .find(|&end| xml[..end].rsplit('<').next().unwrap().contains(&bounds))
        .unwrap();
    let at = at - usize::from(xml[..at].ends_with('/'));
    format!(r#"{} pane-title="{title}"{}"#, &xml[..at], &xml[at..])
}

#[test]
fn a_pane_title_on_part_of_the_app_is_no_dialog() {
    // Material 3's navigation drawer puts "Navigation menu" on a pane a few levels down. Settings
    // goes over another full-screen window here, so that only the pane title can make it a dialog.
    let f = fixture("navbar-three-button");
    let below = |xml: String| {
        xml.replacen("</hierarchy>", &format!("{}</hierarchy>", window("com.example.app", "[0,0][1080,2424]", "")), 1)
    };
    // The top bar of the Compose screen, 6 levels down: part of the window.
    let xml = below(with_pane_title(&f.xml, "[0,0][1080,289]", "Navigation menu"));
    assert_eq!(
        window_kinds(&source_of(&xml, &f.display, f.ime.as_deref())),
        ["Window", "Popover", "Toolbar", "Toolbar"]
    );
    let tree = tree_of(&xml, &f.display, f.ime.as_deref());
    assert!(tree.alert().is_none(), "{:?}", tree.alert());
    assert_not_under_nav_bar(&tree, BEHIND_NAV_BAR);
    // The same title on a node the size of the window marks a dialog, still under the bars.
    let xml = below(with_pane_title(&f.xml, "[0,0][1080,2424]", "Dialog"));
    assert_eq!(window_kinds(&source_of(&xml, &f.display, f.ime.as_deref())), ["Window", "Alert", "Toolbar", "Toolbar"]);
    assert_not_under_nav_bar(&tree_of(&xml, &f.display, f.ime.as_deref()), BEHIND_NAV_BAR);
}

#[test]
fn a_tall_dialog_over_the_app_covers_it_and_stays_under_the_navigation_bar() {
    let f = fixture("navbar-three-button");
    let dialog = window(
        "com.android.settings",
        "[28,150][1052,2260]",
        r#"<android.widget.TextView package="com.android.settings" class="android.widget.TextView" text="Choose one" resource-id="com.android.settings:id/alertTitle" bounds="[80,200][1000,300]" />
           <android.widget.Button package="com.android.settings" class="android.widget.Button" text="OK" resource-id="android:id/button1" bounds="[800,2120][1000,2240]" />"#,
    );
    let xml = with_top_window(&f.xml, &dialog);
    let source = source_of(&xml, &f.display, f.ime.as_deref());
    assert_eq!(window_kinds(&source), ["Window", "Alert", "Toolbar", "Toolbar"]);
    let tree = tree_of(&xml, &f.display, f.ime.as_deref());
    assert_eq!(tree.alert().map(|a| a.label.as_str()), Some("Choose one"));
    assert!(matches!(tree.tap_point(only(&tree, "Unused app settings")), TapPoint::Covered { .. }));
    assert!(matches!(tree.tap_point(only(&tree, "OK")), TapPoint::Center(_)), "its own button is free");
}

#[test]
fn a_full_screen_dialog_over_the_app_is_an_alert_under_the_bars() {
    let f = fixture("navbar-three-button");
    let prompt = window(
        "com.google.android.permissioncontroller",
        "[0,0][1080,2424]",
        r#"<android.widget.TextView package="com.google.android.permissioncontroller" class="android.widget.TextView" text="Allow Camera?" bounds="[100,900][980,1000]" />
           <android.widget.Button package="com.google.android.permissioncontroller" class="android.widget.Button" text="Deny" bounds="[100,2320][980,2400]" />"#,
    );
    let xml = with_top_window(&f.xml, &prompt);
    let source = source_of(&xml, &f.display, f.ime.as_deref());
    assert_eq!(window_kinds(&source), ["Window", "Alert", "Toolbar", "Toolbar"]);
    let tree = tree_of(&xml, &f.display, f.ime.as_deref());
    assert!(matches!(tree.tap_point(only(&tree, "Unused app settings")), TapPoint::Covered { .. }), "under the dialog");
    assert!(matches!(tree.tap_point(only(&tree, "Allow Camera?")), TapPoint::Center(_)));
    assert!(!matches!(tree.tap_point(only(&tree, "Deny")), TapPoint::Center(_)), "under the navigation bar");
}

/// No element of `navbar-three-button`'s Settings window whose centre lies in `over` (window
/// bounds in px, `[l, t, r, b]`) is tapped at its centre in `tree`. Returns how many it checked.
fn assert_app_hidden(tree: &Tree, over: [f64; 4]) -> usize {
    let f = fixture("navbar-three-button");
    let app = tree_of(&f.xml, &f.display, f.ime.as_deref());
    let [l, t, r, b] = over.map(|v| v / 2.625);
    let under = |e: &&Element| {
        let (x, y) = (e.center.0 as f64, e.center.1 as f64);
        (l..=r).contains(&x) && (t..=b).contains(&y)
    };
    let mut checked = 0;
    for a in app.elements.iter().filter(under) {
        let e = tree
            .elements
            .iter()
            .find(|e| {
                (&e.kind, &e.label, &e.name, &e.value, e.center) == (&a.kind, &a.label, &a.name, &a.value, a.center)
            })
            .unwrap_or_else(|| panic!("{} is gone", a.describe()));
        let tap = tree.tap_point(e);
        assert!(!matches!(tap, TapPoint::Center(_)), "{} is under the window: {tap:?}", e.describe());
        checked += 1;
    }
    checked
}

#[test]
fn a_window_over_the_app_without_signals_covers_it() {
    // A full-screen window of another app, listed over Settings: an overlay, or a dialog whose
    // window list was read before the app's window left it.
    let f = fixture("navbar-three-button");
    let overlay = window(
        "com.example.overlay",
        "[0,0][1080,2424]",
        r#"<android.widget.TextView package="com.example.overlay" class="android.widget.TextView" text="Overlay text" bounds="[120,260][960,360]" />"#,
    );
    let xml = with_top_window(&f.xml, &overlay);
    assert_eq!(
        window_kinds(&source_of(&xml, &f.display, f.ime.as_deref())),
        ["Window", "Popover", "Toolbar", "Toolbar"]
    );
    let tree = tree_of(&xml, &f.display, f.ime.as_deref());
    assert!(tree.alert().is_none(), "{:?}", tree.alert());
    assert!(assert_app_hidden(&tree, [0.0, 0.0, 1080.0, 2424.0]) > 15);
    assert!(matches!(tree.tap_point(only(&tree, "Overlay text")), TapPoint::Center(_)));
}

#[test]
fn a_compose_dialog_over_the_app_covers_it() {
    // A tall Compose dialog listed over Settings: its "Dialog" pane title is on its content, which
    // is narrower than the window, so nothing says it is a dialog.
    let f = fixture("navbar-three-button");
    let dialog = window(
        "com.android.settings",
        "[0,142][1080,2298]",
        r#"<android.view.View package="com.android.settings" class="android.view.View" text="" pane-title="Dialog" bounds="[81,200][998,2250]"><android.widget.TextView package="com.android.settings" class="android.widget.TextView" text="Pick a mode" bounds="[120,260][960,360]" /><android.widget.Button package="com.android.settings" class="android.widget.Button" text="Keep this mode" bounds="[700,2100][960,2220]" /></android.view.View>"#,
    );
    let xml = with_top_window(&f.xml, &dialog);
    assert_eq!(
        window_kinds(&source_of(&xml, &f.display, f.ime.as_deref())),
        ["Window", "Popover", "Toolbar", "Toolbar"]
    );
    let tree = tree_of(&xml, &f.display, f.ime.as_deref());
    assert!(tree.alert().is_none(), "{:?}", tree.alert());
    assert!(assert_app_hidden(&tree, [0.0, 142.0, 1080.0, 2298.0]) > 15);
    for own in ["Pick a mode", "Keep this mode"] {
        assert!(matches!(tree.tap_point(only(&tree, own)), TapPoint::Center(_)), "{own} is free");
    }
}

#[test]
fn an_alert_that_reaches_under_the_navigation_bar_stays_under_it() {
    // A dialog that does not cover the screen, from the middle down to the bottom edge: the
    // navigation bar is drawn over its last button.
    let f = fixture("navbar-three-button");
    let dialog = window(
        "com.android.settings",
        "[28,1300][1052,2424]",
        r#"<android.widget.TextView package="com.android.settings" class="android.widget.TextView" text="Choose a mode" resource-id="android:id/alertTitle" bounds="[100,1350][980,1450]" />
           <android.widget.Button package="com.android.settings" class="android.widget.Button" text="Upper choice" bounds="[100,1500][980,1600]" />
           <android.widget.Button package="com.android.settings" class="android.widget.Button" text="Lowest choice" bounds="[100,2320][980,2410]" />"#,
    );
    let xml = with_top_window(&f.xml, &dialog);
    assert_eq!(window_kinds(&source_of(&xml, &f.display, f.ime.as_deref())), ["Window", "Alert", "Toolbar", "Toolbar"]);
    let tree = tree_of(&xml, &f.display, f.ime.as_deref());
    assert_eq!(tree.alert().map(|a| a.label.as_str()), Some("Choose a mode"));
    assert_not_under_nav_bar(&tree, "Lowest choice");
    let title = tree.elements.iter().find(|e| e.name == "alertTitle").expect("the title");
    for clear in [title, only(&tree, "Upper choice")] {
        assert!(matches!(tree.tap_point(clear), TapPoint::Center(_)), "{} is clear of the bar", clear.describe());
    }
}

#[test]
fn an_apps_own_taskbar_container_is_no_bar() {
    let xml = hierarchy(&[window(
        "com.example.app",
        "[0,0][1080,2424]",
        r#"<android.widget.LinearLayout package="com.example.app" class="android.widget.LinearLayout" text="" bounds="[0,0][1080,2424]"><android.widget.FrameLayout package="com.example.app" class="android.widget.FrameLayout" text="" resource-id="com.example.app:id/taskbar_container" bounds="[0,2200][1080,2424]"><android.widget.Button package="com.example.app" class="android.widget.Button" text="Pay" bounds="[100,2250][980,2400]" /></android.widget.FrameLayout></android.widget.LinearLayout>"#,
    )]);
    let source = source_of(&xml, &emulator(), Some(IME));
    assert_eq!(window_kinds(&source), ["Window"]);
    let tree = tree_of(&xml, &emulator(), Some(IME));
    assert!(matches!(tree.tap_point(only(&tree, "Pay")), TapPoint::Center(_)));
}

#[test]
fn landscape_keyboard_covers_what_is_under_it() {
    let f = fixture("keyboard-landscape");
    let screen = f.display.screen();
    assert!(screen.width > screen.height, "{screen:?}");
    let source = source_of(&f.xml, &f.display, f.ime.as_deref());
    assert_eq!(window_kinds(&source), ["Window", "Toolbar", "Keyboard"]);
    assert!(slabs(&source.roots[0].children[2]).len() >= 2, "the keyboard window is tiled with slabs");
    let keyboard = source.roots[0].children[2].frame;
    assert!(keyboard.w * keyboard.h > screen.width * screen.height * 0.5, "too big to be a blocker itself");
    let tree = tree_of(&f.xml, &f.display, f.ime.as_deref());
    let inside = |p: (f64, f64)| {
        p.0 >= keyboard.x && p.0 < keyboard.x + keyboard.w && p.1 >= keyboard.y && p.1 < keyboard.y + keyboard.h
    };
    for text in ["Turn on RCS chats", "Messages"] {
        let tap = tree.tap_point(only(&tree, text));
        match &tap {
            TapPoint::Covered { .. } => {}
            TapPoint::Moved { at, .. } => assert!(!inside(*at), "{text}: {tap:?}"),
            TapPoint::Center(_) => panic!("{text}: {tap:?}"),
        }
    }
    assert!(matches!(tree.tap_point(only(&tree, "Device only")), TapPoint::Center(_)), "above the keyboard");
}

/// The lines of the window of `package` in a dump.
fn window_block(xml: &str, package: &str) -> String {
    let windows = Windows::split(xml);
    windows.blocks[windows.position(package)].join("\r\n")
}

#[test]
fn pixel_settings_home_maps() {
    let f = fixture("pixel-settings-home");
    let source = source_of(&f.xml, &f.display, f.ime.as_deref());
    // Gesture navigation: the dump has no navigation bar window, only the status bar.
    assert_eq!(window_kinds(&source), ["Window", "Toolbar"]);
    let bar = &source.roots[0].children[1];
    assert_eq!((bar.frame.y, (bar.frame.h * 2.625).round()), (0.0, 121.0), "the status bar");
    let tree = tree_of(&f.xml, &f.display, f.ime.as_deref());
    assert_no_bar_text("pixel-settings-home", &bar_texts(&f.xml), &tree);
    let network = only(&tree, "Network & internet");
    assert!(network.in_scroll());
    assert!(matches!(tree.tap_point(network), TapPoint::Center(_)));
    // The account row at the top is read like any other row.
    assert!(matches!(tree.tap_point(only(&tree, "Test User")), TapPoint::Center(_)));
}

#[test]
fn pixel_keyboard_up_maps() {
    let f = fixture("pixel-keyboard-up");
    let raw = tree::parse_hierarchy(&f.xml).unwrap();
    let packages: Vec<&str> = raw.iter().map(|w| w.package.as_str()).collect();
    assert_eq!(packages, [SYSTEM_UI, IME, "com.google.android.settings.intelligence"], "the order of the dump");
    let source = source_of(&f.xml, &f.display, f.ime.as_deref());
    assert_eq!(window_kinds(&source), ["Window", "Toolbar", "Keyboard"]);
    let field = node_named(&source, "open_search_view_edit_text");
    assert_eq!(field.kind, "TextField");
    let keyboard = source.roots[0].children[2].frame;
    assert_eq!(((keyboard.y * 2.625).round(), (keyboard.h * 2.625).round()), (1442.0, 958.0));
    let tree = tree_of(&f.xml, &f.display, f.ime.as_deref());
    // Settings search lays its content out above the docked keyboard: what it shows stays tappable.
    assert!(matches!(tree.tap_point(only(&tree, "No recent search results")), TapPoint::Center(_)));
    // Two "Back": the search screen's, and the keyboard's own back button, which the IME draws
    // in the gesture navigation strip at the bottom of its window.
    let backs = ictl_ui::find(&tree.elements, "Back");
    assert_eq!(backs.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), ["", "input_method_nav_back"]);
    assert!(backs.iter().all(|e| matches!(tree.tap_point(e), TapPoint::Center(_)))); // Gboard's key labels are the English ones, whatever language the phone's keyboard was in.
    for key in ["Delete", "Space", "Shift", "Clipboard", "Settings", "Voice typing", "Emoji button"] {
        only(&tree, key);
    }
}

/// The Pixel's docked keyboard over Pixel Settings home: nothing on the real search screen lies
/// under the keyboard (the app pads its content), so its keyboard window is laid over the home
/// list, where rows reach the bottom of the screen.
#[test]
fn pixel_keyboard_covers_the_rows_under_it() {
    let home = fixture("pixel-settings-home");
    let keyboard = window_block(&fixture("pixel-keyboard-up").xml, IME);
    let xml = with_top_window(&home.xml, &keyboard);
    let source = source_of(&xml, &home.display, Some(IME));
    assert_eq!(window_kinds(&source), ["Window", "Toolbar", "Keyboard"]);
    let tree = tree_of(&xml, &home.display, Some(IME));
    for text in ["Display & touch", "Wallpaper & style"] {
        match tree.tap_point(only(&tree, text)) {
            TapPoint::Covered { by } => assert!(by.starts_with("com.google.android.i"), "{text}: {by}"),
            other => panic!("{text}: {other:?}"),
        }
    }
    assert!(matches!(tree.tap_point(only(&tree, "Network & internet")), TapPoint::Center(_)), "above it");
    // "Storage" is the last row, 2324 px down: it lies under the keyboard's gesture navigation strip
    // (2274 px and below), not under its keys, and the keyboard window covers it all the same.
    let storage = only(&tree, "Storage");
    assert!((storage.visible.y * 2.625).round() >= 2274.0, "under the strip: {storage:?}");
    match tree.tap_point(storage) {
        TapPoint::Covered { by } => assert!(by.starts_with("com.google.android.i"), "Storage: {by}"),
        other => panic!("Storage: {other:?}"),
    }
}

#[test]
fn permission_dialog_is_an_alert() {
    let source = fixture_source("permission-dialog");
    assert_eq!(window_kinds(&source), ["Alert"]);
    let tree = fixture_tree("permission-dialog");
    let alert = tree.alert().expect("an alert");
    assert_eq!(alert.label, "Allow Camera to take pictures and record video?");
    assert!(!ictl_behavior::notes::alert_note(&tree).is_empty());
    // The buttons are inside the alert: it does not cover them.
    assert!(matches!(tree.tap_point(only(&tree, "Don’t allow")), TapPoint::Center(_)));
}

#[test]
fn app_alert_is_an_alert() {
    let source = fixture_source("app-alert");
    assert_eq!(window_kinds(&source), ["Alert", "Toolbar"], "Settings is no dialog package: the alert ids tell");
    let tree = fixture_tree("app-alert");
    assert_eq!(tree.alert().map(|a| a.label.as_str()), Some("Select Private DNS Mode"));
    assert!(matches!(tree.tap_point(only(&tree, "Save")), TapPoint::Center(_)));
}

#[test]
fn compose_dialog_is_an_alert_by_its_pane_title() {
    // A Compose AlertDialog has neither `alertTitle` nor `button1`, and Settings is no dialog
    // package; its `pane-title` tells.
    let source = fixture_source("compose-dialog");
    assert_eq!(window_kinds(&source), ["Alert", "Toolbar"]);
    let tree = fixture_tree("compose-dialog");
    let alert = tree.alert().expect("an alert");
    assert!(alert.label.starts_with("If you disable this app"), "{}", alert.label);
    assert!(!ictl_behavior::notes::alert_note(&tree).is_empty());
    assert!(matches!(tree.tap_point(only(&tree, "Disable app")), TapPoint::Center(_)));
}

#[test]
fn chrome_target_is_found() {
    let tree = fixture_tree("chrome-page");
    let target = only(&tree, "Target");
    assert_eq!(target.kind, "Button");
    assert!(target.in_scroll(), "web content scrolls with the page");
    assert!(matches!(tree.tap_point(target), TapPoint::Center(_)));
}

#[test]
fn compose_screen_is_read() {
    let source = fixture_source("compose-app-info");
    assert_eq!(window_kinds(&source), ["Window", "Toolbar"]);
    assert!(source.nodes().any(|n| n.kind == "ScrollView"));
    let tree = fixture_tree("compose-app-info");
    for text in ["App info", "Force stop", "Navigate up", "Permissions"] {
        only(&tree, text);
    }
}

#[test]
fn scrolled_list_is_a_scroll_area() {
    let tree = fixture_tree("settings-list-scrolled");
    let storage = only(&tree, "Storage");
    assert!(storage.in_scroll());
    assert!(matches!(tree.tap_point(storage), TapPoint::Center(_)));
    assert!(ictl_ui::find(&tree.elements, "Network & internet").is_empty(), "scrolled out of sight");
}

#[test]
fn elements_have_text() {
    for name in ALL {
        let tree = fixture_tree(name);
        assert!(!tree.elements.is_empty(), "{name}");
        for e in &tree.elements {
            assert!(!(e.label.is_empty() && e.name.is_empty() && e.value.is_empty()), "{name}: {}", e.describe());
        }
    }
}

#[test]
fn every_fixture_has_a_display_and_no_email() {
    assert!(has_email("x name.surname@example.com y") && !has_email("127.0.0.1:18080 @ home"));
    for name in ALL {
        let f = fixture(name);
        let screen = f.display.screen();
        assert_eq!((screen.width.min(screen.height) * 2.625).round(), 1080.0, "{name}");
        assert!(!has_email(&f.xml), "{name} has something like an email address");
    }
}

/// `[a-z0-9._-]+@[a-z0-9-]+\.[a-z]`, the check from the constraints, without a regex crate.
fn has_email(s: &str) -> bool {
    let b = s.to_ascii_lowercase().into_bytes();
    let local = |c: u8| c.is_ascii_alphanumeric() || b"._-".contains(&c);
    let domain = |c: u8| c.is_ascii_alphanumeric() || c == b'-';
    (1..b.len()).any(|at| {
        let rest = &b[at + 1..];
        let n = rest.iter().take_while(|&&c| domain(c)).count();
        b[at] == b'@'
            && local(b[at - 1])
            && n > 0
            && rest.get(n) == Some(&b'.')
            && rest.get(n + 1).is_some_and(u8::is_ascii_lowercase)
    })
}

#[test]
fn bad_xml_is_an_error() {
    let display = emulator();
    let dialogs = dialog_packages();
    let ctx = MapCtx { display: &display, ime_package: None, dialog_packages: &dialogs };
    let full = hierarchy(&[window("com.example.app", "[0,0][1080,2424]", "")]);
    assert!(tree::to_source(&full, &ctx).is_ok());
    for bad in [&full[..full.len() - 20], "", "<node />", "<hierarchy><a></b></hierarchy>", "not xml at all <"] {
        assert!(tree::parse_hierarchy(bad).is_err(), "{bad:?}");
        assert!(tree::to_source(bad, &ctx).is_err(), "{bad:?}");
        assert!(tree::to_tree(bad, &ctx).is_err(), "{bad:?}");
    }
    let deep = format!("<hierarchy>{}{}</hierarchy>", "<a>".repeat(600), "</a>".repeat(600));
    assert!(tree::parse_hierarchy(&deep).is_err(), "too deep to walk");
}

#[test]
fn hierarchy_keeps_the_android_fields() {
    let raw = tree::parse_hierarchy(&fixture("keyboard-up").xml).unwrap();
    assert_eq!(raw.len(), 3, "status bar, keyboard, app");
    let mut stack: Vec<&tree::AndroidNode> = raw.iter().collect();
    let mut field = None;
    while let Some(n) = stack.pop() {
        if n.resource_id.ends_with(":id/open_search_view_edit_text") {
            field = Some(n);
        }
        stack.extend(&n.children);
    }
    let field = field.unwrap();
    assert_eq!(field.class, "android.widget.EditText");
    assert_eq!(field.package, "com.google.android.settings.intelligence");
    assert_eq!(field.text, "on");
    assert_eq!(field.bounds_px, [126, 142, 933, 331]);
    assert!(field.focused && field.clickable && !field.password && !field.scrollable);
}

/// The app is the lowest window that covers the screen: its package is the tree's app, which a
/// tap from a cached tree checks against the app that has the focus now.
#[test]
fn the_app_window_names_the_app() {
    assert_eq!(fixture_source("settings-home").app_bundle.as_deref(), Some("com.android.settings"));
    assert_eq!(fixture_tree("settings-home").app_bundle.as_deref(), Some("com.android.settings"));
    assert_eq!(fixture_tree("pixel-settings-home").app_bundle.as_deref(), Some("com.android.settings"));
    // Not the keyboard, nor the status bar listed before it.
    assert_eq!(
        fixture_tree("pixel-keyboard-up").app_bundle.as_deref(),
        Some("com.google.android.settings.intelligence")
    );
    // A dialog that leaves part of the screen free is no app window, and there is none under it.
    assert_eq!(fixture_tree("permission-dialog").app_bundle, None);
}
