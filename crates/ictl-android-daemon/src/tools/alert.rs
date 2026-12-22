//! A system dialog in front (spec 5.10): a permission prompt, an app that isn't responding, SystemUI's own dialogs.
//! Taps and swipes land on it while the tool says they succeeded, so an action without `then` asks after it is done.
//! A dialog the app itself opens is the settled tree's [`ictl_behavior::notes::alert_note`], as on iOS.

use ictl_android::oem::{self, OemProfile};
use ictl_behavior::notes::alert_msg;
use ictl_behavior::{Failure, Surface};
use ictl_ui::Tree;

use crate::core::Inner;
use crate::scope::SYSTEM_UI;

/// The system itself: "App isn't responding" and its other dialogs
pub(crate) const SYSTEM: &str = "android";

/// Whether the window with the input focus ([`Surface::foreground`]) is one that shows system dialogs: the maker's
/// dialog package ([`OemProfile::dialog_packages`]), the system's (`android`) or SystemUI's. Whether one shows now
/// is [`system_dialog_up`]
pub(crate) fn dialog_owner(profile: &OemProfile, owner: &str) -> bool {
    owner == SYSTEM_UI || owner == SYSTEM || profile.dialog_packages.iter().any(|p| p == owner)
}

/// A system dialog up (ruling R18): the focus is a [`dialog_owner`]'s and its tree shows a dialog
/// ([`Tree::alert`]). The permission controller's full-screen pages (Settings › Permissions) are of a dialog package
/// and no dialog, and SystemUI's shade isn't one either. For [`alert_check`] and a scoped task's app in front
/// ([`crate::scope`]: a dialog is the system's, in every task's scope)
pub(crate) fn system_dialog_up(profile: &OemProfile, owner: &str, tree: &Tree) -> bool {
    dialog_owner(profile, owner) && tree.alert().is_some()
}

/// A system dialog in front: the note for the agent (the iOS daemon's `alert_msg`, its words) and the dialog's own
/// text; `("", None)` when there is none ([`system_dialog_up`]), or no agent to ask. The text is the dialog's: its
/// first text, else its package. As the iOS daemon's `alert_check` (`ictl-daemon/src/tools/observe.rs`), which asks
/// only when SpringBoard is in front
pub(crate) async fn alert_check(g: &mut Inner) -> Result<(String, Option<String>), Failure> {
    let profile = oem::detect(g.current.as_ref().map(|c| &c.props).unwrap_or(&Default::default()));
    let Some(dev) = g.surface() else { return Ok((String::new(), None)) };
    let Some(owner) = dev.foreground().await? else { return Ok((String::new(), None)) };
    // the tree is read only when the focus may be a dialog's
    if !dialog_owner(profile, &owner) {
        return Ok((String::new(), None));
    }
    let tree = dev.tree().await?;
    if !system_dialog_up(profile, &owner, &tree) {
        return Ok((String::new(), None));
    }
    let Some(dialog) = tree.alert() else { return Ok((String::new(), None)) };
    let text = [&dialog.label, &dialog.name].into_iter().find(|s| !s.is_empty()).cloned().unwrap_or(owner);
    Ok((alert_msg(&text), Some(text)))
}
