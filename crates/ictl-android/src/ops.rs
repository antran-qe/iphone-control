//! What the Android daemon's tools need from a device beyond the shared loops' [`Surface`]:
//! keys, text, long presses and multiple taps, the shell and installs. [`AndroidOps`] is
//! implemented by [`crate::surface::AndroidSurface`] on a real device and, behind the `fake`
//! feature, by `crate::fake::FakeDevice` for the daemon's tests.
//!
//! Coordinates are in dp in the current rotation, as for [`Surface`]. An input is sent once: a
//! failed one carries what is known of its delivery and is never sent again, not even another
//! way (`input text` after a `setText` that may have landed).

use crate::keyguard::Bouncer;
use ictl_behavior::{Failure, Surface};
use ictl_types::DisplayGeometry;
use std::collections::BTreeMap;
use std::future::Future;
use std::path::Path;
use std::time::Duration;

pub use crate::adb::ShellOutput;
pub use crate::u2::{MULTI_TAP_GAP_MS, SEQUENCE_GAP_MS};

/// `KEYCODE_HOME`.
pub const HOME: u32 = 3;
/// `KEYCODE_BACK`.
pub const BACK: u32 = 4;
/// `KEYCODE_APP_SWITCH`: the recent apps.
pub const APP_SWITCH: u32 = 187;
/// `KEYCODE_POWER`.
pub const POWER: u32 = 26;
/// `KEYCODE_VOLUME_UP`.
pub const VOLUME_UP: u32 = 24;
/// `KEYCODE_VOLUME_DOWN`.
pub const VOLUME_DOWN: u32 = 25;
/// `KEYCODE_ENTER`.
pub const ENTER: u32 = 66;
/// `KEYCODE_WAKEUP`: turns the screen on, and does nothing when it is on.
pub const WAKEUP: u32 = 224;

/// The element that has the input focus.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FocusedField {
    /// The agent's id of the element, for [`AndroidOps::set_text`].
    pub id: String,
    /// The kind in the iOS vocabulary (`TextField`, `SecureTextField`, ...), from the element's
    /// class and its `password` flag, as the tree names it.
    pub kind: String,
    /// What the field holds; empty when it shows its hint. For a password field
    /// (`SecureTextField`) it is the mask the field shows (`•••`), not the password.
    pub text: String,
    /// The element's `password` flag. A class the kind table doesn't know (a `TextInputEditText`,
    /// a custom view) gets no `SecureTextField` kind, but still holds a password when it is set.
    pub password: bool,
}

/// A device as the Android daemon's tools drive it, on top of [`Surface`].
///
/// Every method returns `impl Future<..> + Send` instead of being an `async fn`, as [`Surface`]
/// does: the daemon's request futures must be `Send`.
pub trait AndroidOps: Surface + Send {
    /// Touch at `at`, hold for `secs` seconds, lift: one gesture.
    fn long_press(&mut self, at: (f64, f64), secs: f64) -> impl Future<Output = Result<(), Failure>> + Send;

    /// `count` taps at `at` as one gesture, [`MULTI_TAP_GAP_MS`] apart.
    fn tap_count(&mut self, at: (f64, f64), count: u32) -> impl Future<Output = Result<(), Failure>> + Send;

    /// The `points` tapped one after the other as one gesture, [`SEQUENCE_GAP_MS`] apart (keys of
    /// one keyboard). No points, or a point that is no number, sends nothing.
    fn tap_sequence(&mut self, points: &[(f64, f64)]) -> impl Future<Output = Result<(), Failure>> + Send;

    /// Touch at `from`, rest there `hold` seconds, move to `to` over `secs` seconds, lift: one
    /// gesture (a drag). [`Surface::swipe`] is the same without the rest.
    fn held_swipe(
        &mut self,
        from: (f64, f64),
        to: (f64, f64),
        hold: f64,
        secs: f64,
    ) -> impl Future<Output = Result<(), Failure>> + Send;

    /// Press a key by its Android keycode ([`HOME`], [`BACK`], ...).
    fn key(&mut self, keycode: u32) -> impl Future<Output = Result<(), Failure>> + Send;

    /// The element with the input focus; `None` when no element has it.
    fn focused_field(&mut self) -> impl Future<Output = Result<Option<FocusedField>, Failure>> + Send;

    /// Put `text` into the field `field_id` through the agent: in place of what it holds when
    /// `replace`, else after it. Any text, not only ASCII.
    /// Adding to a password field is refused before anything is written ([`Failure::preflight`]).
    fn set_text(
        &mut self,
        field_id: &str,
        text: &str,
        replace: bool,
    ) -> impl Future<Output = Result<(), Failure>> + Send;

    /// Type `text` into whatever has the focus with the shell's `input text`. Only printable
    /// ASCII: anything else is refused before it is sent ([`Failure::preflight`]).
    fn input_text_ascii(&mut self, text: &str) -> impl Future<Output = Result<(), Failure>> + Send;

    /// Whether the keyboard is up (`mInputShown=true` in `dumpsys input_method`).
    fn ime_shown(&mut self) -> impl Future<Output = Result<bool, Failure>> + Send;

    /// What the keyguard asks for, read from the agent's hierarchy now ([`Bouncer::None`] when no
    /// bouncer is up). A read: it sends nothing to the device.
    fn bouncer(&mut self) -> impl Future<Output = Result<Bouncer, Failure>> + Send;

    /// Run `cmd` in the device's shell. Exiting non-zero is not an error: see
    /// [`ShellOutput::code`].
    fn shell(&mut self, cmd: &str, timeout: Duration) -> impl Future<Output = Result<ShellOutput, Failure>> + Send;

    /// Install the APK at `apk` (on this machine). A refusal carries `pm`'s own words.
    fn install(&mut self, apk: &Path) -> impl Future<Output = Result<(), Failure>> + Send;

    /// The display of the latest read of the screen: a coordinate measured on another one is
    /// stale.
    fn geometry(&self) -> DisplayGeometry;

    /// The device's system properties, as read when it was connected.
    fn device_props(&self) -> &BTreeMap<String, String>;
}

/// Whether `input text` can type `text` as it is: printable ASCII only, and no `%s`, which
/// `input text` types as a space. Refused before anything is sent.
pub(crate) fn check_input_text(text: &str) -> Result<(), Failure> {
    if !text.chars().all(|c| c == ' ' || c.is_ascii_graphic()) {
        return Err(Failure::preflight(ictl_l10n::tr!(
            "这段文字含有可打印 ASCII 以外的字符，`input text` 打不出来；什么都没有输入",
            "The text has characters other than printable ASCII, which `input text` cannot type; nothing was typed"
        )));
    }
    if text.contains("%s") {
        return Err(Failure::preflight(ictl_l10n::tr!(
            "`input text` 会把文字里的 %s 打成空格；什么都没有输入",
            "`input text` would type the %s in the text as a space; nothing was typed"
        )));
    }
    Ok(())
}
