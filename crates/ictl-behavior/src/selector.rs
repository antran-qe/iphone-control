//! Selector decisions copied from `ictl-daemon/src/tools/mod.rs`.

use ictl_ui as elements;

/// Converts a protocol [`crate::protocol::ElementSelector`] + `text` into an [`elements::Selector`]
pub fn ui_selector<'a>(text: &'a str, sel: &'a crate::protocol::ElementSelector) -> elements::Selector<'a> {
    let mode = match sel.mode {
        crate::protocol::MatchMode::Auto => elements::MatchMode::Auto,
        crate::protocol::MatchMode::Exact => elements::MatchMode::Exact,
        crate::protocol::MatchMode::Contains => elements::MatchMode::Contains,
    };
    elements::Selector { text, kind: sel.kind.as_deref(), id: sel.id.as_deref(), mode }
}

/// Human-readable description of a selector target; matches plain `text` verbatim when no extra filters are set
pub fn describe_selector(text: &str, sel: &crate::protocol::ElementSelector) -> String {
    if sel.is_empty() {
        return text.to_owned();
    }
    let mut parts = Vec::new();
    if !text.is_empty() {
        parts.push(format!("\"{text}\""));
    }
    if let Some(kind) = sel.kind.as_deref().filter(|s| !s.is_empty()) {
        parts.push(format!("kind={kind}"));
    }
    if let Some(id) = sel.id.as_deref().filter(|s| !s.is_empty()) {
        parts.push(format!("id=\"{id}\""));
    }
    match sel.mode {
        crate::protocol::MatchMode::Auto => {}
        crate::protocol::MatchMode::Exact => parts.push("match=exact".to_owned()),
        crate::protocol::MatchMode::Contains => parts.push("match=contains".to_owned()),
    }
    parts.join(", ")
}
