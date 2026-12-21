//! A system dialog in front (spec 5.10): a permission prompt, an app that isn't responding, SystemUI's own dialogs.
//! Taps and swipes land on it while the tool says they succeeded, so an action without `then` asks after it is done.
//! A dialog the app itself opens is the settled tree's [`ictl_behavior::notes::alert_note`], as on iOS.

use ictl_android::oem;
use ictl_behavior::notes::alert_msg;
use ictl_behavior::{Failure, Surface};

use crate::core::Inner;

/// SystemUI: its dialogs are system dialogs; its shade and bars are not dialogs at all
const SYSTEM_UI: &str = "com.android.systemui";
/// The system itself: "App isn't responding" and its other dialogs
const SYSTEM: &str = "android";

/// A system dialog in front: the note for the agent (the iOS daemon's `alert_msg`, its words) and the dialog's own
/// text; `("", None)` when there is none, or no agent to ask.
///
/// The window with the input focus ([`Surface::foreground`]) is the maker's dialog package
/// ([`oem::OemProfile::dialog_packages`]), the system's (`android`) or SystemUI's, and the tree shows a dialog
/// ([`ictl_ui::Tree::alert`]): the permission controller's full-screen pages (Settings › Permissions) are of a dialog
/// package and no dialog, and SystemUI's shade isn't one either. The text is the dialog's: its first text, else its
/// package. As the iOS daemon's `alert_check` (`ictl-daemon/src/tools/observe.rs`), which asks only when SpringBoard
/// is in front
pub(crate) async fn alert_check(g: &mut Inner) -> Result<(String, Option<String>), Failure> {
    let profile = oem::detect(g.current.as_ref().map(|c| &c.props).unwrap_or(&Default::default()));
    let Some(dev) = g.surface() else { return Ok((String::new(), None)) };
    let Some(owner) = dev.foreground().await? else { return Ok((String::new(), None)) };
    let system = owner == SYSTEM_UI || owner == SYSTEM || profile.dialog_packages.contains(&owner);
    if !system {
        return Ok((String::new(), None));
    }
    let tree = dev.tree().await?;
    let Some(dialog) = tree.alert() else { return Ok((String::new(), None)) };
    let text = [&dialog.label, &dialog.name].into_iter().find(|s| !s.is_empty()).cloned().unwrap_or(owner);
    Ok((alert_msg(&text), Some(text)))
}
