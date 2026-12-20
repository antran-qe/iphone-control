//! The `kind` of a node in the iOS vocabulary (spec 5.6), so selectors, prompts and
//! [`ictl_ui::Tree::of`] treat Android elements as they treat iOS ones.

use super::AndroidNode;

/// Input fields: their `value` is their text.
pub(super) const FIELDS: [&str; 2] = ["TextField", "SecureTextField"];

/// The kind of `n`: from its class when the table knows it, else from what the node does
/// (Compose nodes and plain layouts have no telling class).
pub(super) fn of(n: &AndroidNode) -> &'static str {
    let class = n.class.rsplit('.').next().unwrap_or_default();
    let by_class = match class {
        "Button" | "ImageButton" => "Button",
        "TextView" => "StaticText",
        "EditText" | "AutoCompleteTextView" | "MultiAutoCompleteTextView" if n.password => "SecureTextField",
        "EditText" | "AutoCompleteTextView" | "MultiAutoCompleteTextView" => "TextField",
        "CheckBox" => "CheckBox",
        "Switch" | "ToggleButton" => "Switch",
        // Not in the spec's table. A spinner reports itself scrollable, but it is a button that
        // opens a list, not an area to swipe.
        "Spinner" => "PopUpButton",
        "ImageView" => "Image",
        "RecyclerView" | "ListView" | "GridView" | "ScrollView" | "HorizontalScrollView" | "NestedScrollView" => {
            "ScrollView"
        }
        "WebView" => "WebView",
        // Not `ActivityIndicator`, which would set `Tree::loading`: the dump does not tell a
        // spinner from a determinate bar. UiAutomator2 v10.6.6 writes both with `text="0.0"` (the
        // range's current value; API 36 gives an indeterminate bar a range too) and has no
        // attribute for the state description. A storage bar would then keep a screen loading.
        "ProgressBar" => "Other",
        _ => "",
    };
    if !by_class.is_empty() {
        by_class
    } else if n.scrollable {
        "ScrollView"
    } else if n.checkable {
        "CheckBox"
    } else if has_text(n) && n.clickable {
        "Button"
    } else if has_text(n) {
        "StaticText"
    } else {
        "Other"
    }
}

fn has_text(n: &AndroidNode) -> bool {
    !n.text.trim().is_empty() || !n.content_desc.trim().is_empty()
}

/// A `ProgressBar` (or a subclass reported as one): its text is its value, not a label.
pub(super) fn is_progress(n: &AndroidNode) -> bool {
    n.class.rsplit('.').next() == Some("ProgressBar")
}
