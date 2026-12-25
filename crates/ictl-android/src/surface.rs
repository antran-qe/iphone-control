//! A real device as the shared loops see it: [`AndroidSurface`] implements
//! [`ictl_behavior::Surface`] over adb and the UiAutomator2 agent.
//!
//! Everything goes out in dp, in the orientation the screen has now. The screen is read again
//! for every [`Surface::screen`] and every [`Surface::tree`], never taken from a cache: a tap from
//! a cached tree compares the tree's screen with the screen now, and a stale one would hide a
//! turn of the phone. A tap or swipe is converted to px with the display of the latest read.
//!
//! Inputs (gestures, keys, typing, [`AndroidOps::shell`], installs) go to the agent's target and
//! are sent once. A failed one keeps what the agent's client knows of its delivery
//! ([`U2Error::delivery`]) and is never sent again.
//!
//! Reads (the display, the window state, the keyboard, the tree, screenshots) go to the read
//! target when one is set ([`AndroidSurface::set_read_target`]: USB while the agent runs over
//! Wi-Fi). A read that failed there is asked once more of the agent's target; a read changes
//! nothing on the device, so asking twice is safe.
//!
//! A turn of the phone from 90° to 270° (or back) keeps the screen's size, so the shared loops'
//! size check does not see it. The surface remembers the rotation of its latest view of the
//! screen (a tree or a screenshot), and a gesture after a read of the screen in another rotation
//! is refused, nothing sent, until the screen is looked at again.

use crate::adb::{Adb, AdbError, AdbTarget, ShellOutput, sh_quote};
use crate::display::{self, Display};
use crate::keyguard::{self, Bouncer};
use crate::oem::{self, OemProfile};
use crate::ops::{self, AndroidOps, FocusedField};
use crate::system::{self, LockState};
use crate::tree::{self, MapCtx};
use crate::u2::{U2Client, U2Error};
use ictl_behavior::{Failure, LockCheck, Surface};
use ictl_protocol::{Delivery, FailureStage};
use ictl_types::DisplayGeometry;
use ictl_ui::{ScreenSize, Tree};
use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

/// Size, density and the rotation of display 0, in one shell: `wm size` and `wm density` (`wm`
/// is a script that runs `cmd window`), then display 0's logical display info. Measured through
/// this crate: about 60 ms on an emulator and 250 ms on a Pixel 8a; a tree read (0.5 to 0.65 s on
/// the Pixel) runs beside it, so a tree costs about 50 ms more than the agent's `source` alone.
const GEOMETRY_CMD: &str = "cmd window size; cmd window density; dumpsys display | grep -F 'mOverrideDisplayInfo='";
const WINDOW_CMD: &str = "dumpsys window";
const IME_CMD: &str = "settings get secure default_input_method";
const IME_SHOWN_CMD: &str = "dumpsys input_method";
/// `dumpsys` and `settings` are quick; this only stops a frozen device from holding a call.
const SHELL_TIMEOUT: Duration = Duration::from_secs(10);
/// What `input text` may take per character on top of [`SHELL_TIMEOUT`]: it sends a key event
/// or two for each.
const INPUT_TEXT_PER_CHAR: Duration = Duration::from_millis(20);
/// How long one read of the UI tree may take.
const SOURCE_TIMEOUT: Duration = Duration::from_secs(10);

/// One Android device driven through the UiAutomator2 agent.
#[derive(Debug)]
pub struct AndroidSurface {
    adb: Adb,
    /// The device, by adb's transport id when adb gave one: the connection the agent runs on, where
    /// every input goes. Addressed by the transport id, a serial reused by another device is never
    /// reached.
    target: AdbTarget,
    /// Where reads go when it is another connection than `target` (USB while the agent runs over
    /// Wi-Fi); `None` when they go to `target`.
    read_target: Option<AdbTarget>,
    client: U2Client,
    /// The display of the latest read: what a tap or swipe is converted to px with.
    display: Display,
    /// The rotation of the latest view of the screen, a tree or a screenshot, which is what a
    /// point is measured on; `None` before the first. A gesture after a read of the screen in
    /// another rotation is refused.
    view_rotation: Option<u16>,
    /// The package of the input method: its window is the keyboard.
    ime: Option<String>,
    profile: &'static OemProfile,
    /// The system properties read by [`AndroidSurface::connect`].
    props: BTreeMap<String, String>,
}

impl AndroidSurface {
    /// Read the device (its properties, display, keyboard and maker profile) and open a session
    /// with the agent. The agent must already answer: starting it is the caller's
    /// ([`crate::agent::start`], [`crate::agent::wait_ready`]).
    pub async fn connect(adb: Adb, target: AdbTarget) -> Result<AndroidSurface, String> {
        let props = adb.getprops(&target).await.map_err(|e| {
            let serial = target.serial();
            ictl_l10n::trf!("读不到 {serial} 的系统属性：{e}", "Cannot read the system properties of {serial}: {e}")
        })?;
        let profile = oem::detect(&props);
        let display = read_display(&adb, &target).await?;
        let ime = read_ime(&adb, &target).await?;
        let client = U2Client::new(adb.clone(), target.clone());
        client
            .new_session()
            .await
            .map_err(|e| ictl_l10n::trf!("打不开 UiAutomator2 会话：{e}", "Cannot open a UiAutomator2 session: {e}"))?;
        Ok(AndroidSurface { adb, target, read_target: None, client, display, view_rotation: None, ime, profile, props })
    }

    /// Send the reads that follow, this surface's and its agent client's, over `read` (the USB
    /// connection while the agent runs over Wi-Fi). `None`, or the agent's own target, sends them
    /// to the agent's target. Inputs always go to the agent's target.
    pub fn set_read_target(&mut self, read: Option<AdbTarget>) {
        self.read_target = read.filter(|read| *read != self.target);
        self.client.set_read_target(self.read_target.clone());
    }

    /// Where reads go now: the read target, or the agent's target when none is set.
    pub fn read_target(&self) -> AdbTarget {
        self.read_target.clone().unwrap_or_else(|| self.target.clone())
    }

    /// A shell command that only reads: run on the read target, and when adb fails there, once
    /// more on the agent's target. A command that ran and exited with an error is not run again.
    async fn read_shell(&self, cmd: &str, timeout: Duration) -> Result<ShellOutput, AdbError> {
        if let Some(read) = &self.read_target
            && let Ok(out) = self.adb.shell(read, cmd, timeout).await
        {
            return Ok(out);
        }
        self.adb.shell(&self.target, cmd, timeout).await
    }

    /// The display now ([`read_display`]), read over [`AndroidSurface::read_shell`].
    async fn current_display(&self) -> Result<Display, String> {
        let out = self.read_shell(GEOMETRY_CMD, SHELL_TIMEOUT).await.map_err(screen_unread)?;
        parse_display(&out.text())
    }

    /// Whether the agent works ([`crate::agent::alive`]), checked through this surface's own
    /// session. A health check must use this, never a client of its own: the agent keeps one
    /// session at a time, and one opened by another client makes this one's id unknown to it
    /// (`invalid session id`, seen on the emulator), so every call of this surface would fail.
    pub async fn alive(&self) -> bool {
        crate::agent::alive(&self.client).await
    }

    /// Refuse a gesture when the screen was read in another rotation than the latest tree or
    /// screenshot: a point measured on it would land elsewhere. A turn by half (90° to 270°) keeps the
    /// size, so nothing else catches it.
    fn check_turn(&self) -> Result<(), Failure> {
        let now = self.display.geometry().rotation;
        match self.view_rotation {
            Some(then) if then != now => Err(Failure::preflight(ictl_l10n::trf!(
                "屏幕转了方向（{then}° → {now}°），没有点按；请重新读取界面",
                "The display turned ({then}° → {now}°), nothing was tapped; read the screen again"
            ))),
            _ => Ok(()),
        }
    }

    /// The output of `dumpsys window`.
    async fn window_dump(&self) -> Result<String, Failure> {
        let fail = |e: &dyn std::fmt::Display| {
            Failure::msg(ictl_l10n::trf!("读不到窗口状态：{e}", "Cannot read the window state: {e}"))
        };
        let out = self.read_shell(WINDOW_CMD, SHELL_TIMEOUT).await.map_err(|e| fail(&e))?;
        if out.code != 0 {
            return Err(fail(&format!("`{WINDOW_CMD}` exited with {}", out.code)));
        }
        Ok(out.text())
    }

    /// A point in dp as px on the display of the latest read: rounded to the nearest px (as the
    /// iOS HID path rounds a point to its HID units, `ictl-device/src/hid.rs` `to_hid`), and kept
    /// on the screen as that path clamps it.
    fn to_px(&self, dp: (f64, f64)) -> Result<(i32, i32), Failure> {
        if !(dp.0.is_finite() && dp.1.is_finite()) {
            return Err(Failure::preflight(ictl_l10n::trf!(
                "坐标不是有效的数：({0}, {1})",
                "The point isn't a valid number: ({0}, {1})",
                dp.0,
                dp.1
            )));
        }
        let (x, y) = self.display.to_px(dp);
        let (w, h) = self.display.size_px();
        let on_screen = |v: f64, size: u32| v.round().clamp(0.0, f64::from(size.saturating_sub(1))) as i32;
        Ok((on_screen(x, w), on_screen(y, h)))
    }
}

/// The display of `target` now: size, density and rotation. A rotation that cannot be read is an
/// error, never taken as upright: display 0's logical display info is `null` for a moment before
/// the window manager sets it, and a tap converted with a guessed rotation would land elsewhere.
pub async fn read_display(adb: &Adb, target: impl Into<AdbTarget>) -> Result<Display, String> {
    let out = adb.shell(target, GEOMETRY_CMD, SHELL_TIMEOUT).await.map_err(screen_unread)?;
    parse_display(&out.text())
}

/// Why the display could not be read: the shell of [`GEOMETRY_CMD`] failed.
fn screen_unread(e: AdbError) -> String {
    ictl_l10n::trf!("读不到屏幕状态：{e}", "Cannot read the screen state: {e}")
}

/// The display in what [`GEOMETRY_CMD`] printed ([`read_display`]).
fn parse_display(text: &str) -> Result<Display, String> {
    let rotation = display::parse_rotation(text).ok_or_else(|| {
        ictl_l10n::tr!(
            "读不到屏幕的旋转方向（dumpsys display 里没有内置屏幕的 mOverrideDisplayInfo）",
            "Cannot read the screen rotation (dumpsys display has no mOverrideDisplayInfo for the built-in display)"
        )
        .to_owned()
    })?;
    // The output holds `wm size`'s and `wm density`'s lines; `parse` finds each by its key.
    Display::parse(text, text, rotation)
        .map_err(|e| ictl_l10n::trf!("读不懂屏幕尺寸或密度：{e}", "Cannot read the screen size or density: {e}"))
}

/// The package of the current input method; `None` when none is set. A `settings` that fails is
/// an error, not "no input method": the keyboard would then be taken for an overlay.
async fn read_ime(adb: &Adb, target: &AdbTarget) -> Result<Option<String>, String> {
    let fail = |e: &dyn std::fmt::Display| {
        ictl_l10n::trf!("读不到当前输入法：{e}", "Cannot read the current input method: {e}")
    };
    let out = adb.shell(target, IME_CMD, SHELL_TIMEOUT).await.map_err(|e| fail(&e))?;
    if out.code != 0 {
        return Err(fail(&format!("`{IME_CMD}` exited with {}", out.code)));
    }
    Ok(system::default_ime(&out.text()))
}

/// Whether `dumpsys input_method` says the keyboard is up; `None` when it does not say. The
/// field is on a line of its own on API 36, among others on older releases.
fn input_shown(dumpsys: &str) -> Option<bool> {
    dumpsys.split_whitespace().find_map(|field| match field.strip_prefix("mInputShown=")? {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    })
}

/// A failed input: its delivery as the client knows it; nothing sent is the connection's fault,
/// anything else is the reply's.
fn input_failure(e: U2Error) -> Failure {
    let delivery = e.delivery();
    let stage = match delivery {
        Delivery::NotSent => FailureStage::Connect,
        Delivery::Sent | Delivery::Unknown => FailureStage::Reply,
    };
    Failure::action(delivery, stage, e)
}

/// A shell command that did not complete. The adb server refusing the stream (not running, no
/// such device) is before the command started; anything later may have run it.
fn shell_failure(cmd: &str, e: AdbError) -> Failure {
    let message = ictl_l10n::trf!(
        "设备上的命令 `{cmd}` 没有完成：{e}",
        "The command `{cmd}` did not complete on the device: {e}"
    );
    match e {
        AdbError::NotRunning | AdbError::Failed(_) => {
            Failure::action(Delivery::NotSent, FailureStage::Connect, message)
        }
        AdbError::Io(_) | AdbError::Protocol(_) => Failure::action(Delivery::Unknown, FailureStage::Reply, message),
    }
}

/// A duration in seconds as whole ms, refused before anything is sent when it is no number of
/// seconds.
fn to_ms(secs: f64) -> Result<u64, Failure> {
    if !(secs.is_finite() && secs >= 0.0) {
        return Err(Failure::preflight(ictl_l10n::trf!(
            "长按时长不是有效的秒数：{secs}",
            "The long-press duration isn't a valid number of seconds: {secs}"
        )));
    }
    Ok((secs * 1000.0).round() as u64)
}

impl Surface for AndroidSurface {
    async fn screen(&mut self) -> Result<ScreenSize, Failure> {
        self.display = self.current_display().await.map_err(Failure::preflight)?;
        Ok(self.display.screen())
    }

    /// The tree and the display are read side by side, and the tree mapped with that display.
    async fn tree(&mut self) -> Result<Tree, Failure> {
        let (xml, display) = tokio::join!(self.client.source(SOURCE_TIMEOUT), self.current_display());
        let xml = xml.map_err(Failure::msg)?;
        self.display = display.map_err(Failure::msg)?;
        let ctx = MapCtx {
            display: &self.display,
            ime_package: self.ime.as_deref(),
            dialog_packages: &self.profile.dialog_packages,
        };
        let tree = tree::to_tree(&xml, &ctx).map_err(|e| {
            Failure::msg(ictl_l10n::trf!(
                "读不懂 UiAutomator2 的界面树：{e}",
                "Cannot read UiAutomator2's UI tree: {e}"
            ))
        })?;
        self.view_rotation = Some(self.display.geometry().rotation);
        Ok(tree)
    }

    /// The picture is taken in the rotation of the latest read of the screen (a caller reads
    /// [`Surface::screen`] with it), so a point measured on it is in that rotation.
    async fn screenshot_png(&mut self) -> Result<Vec<u8>, Failure> {
        let png = self.client.screenshot().await.map_err(Failure::msg)?;
        self.view_rotation = Some(self.display.geometry().rotation);
        Ok(png)
    }

    async fn tap(&mut self, at: (f64, f64)) -> Result<(), Failure> {
        self.check_turn()?;
        let (x, y) = self.to_px(at)?;
        self.client.tap(x, y).await.map_err(input_failure)
    }

    async fn swipe(&mut self, from: (f64, f64), to: (f64, f64), secs: f64) -> Result<(), Failure> {
        self.check_turn()?;
        if !(secs.is_finite() && secs >= 0.0) {
            return Err(Failure::preflight(ictl_l10n::trf!(
                "滑动时长不是有效的秒数：{secs}",
                "The swipe duration isn't a valid number of seconds: {secs}"
            )));
        }
        let (from, to) = (self.to_px(from)?, self.to_px(to)?);
        let ms = (secs * 1000.0).round() as u64;
        self.client.swipe(from, to, ms).await.map_err(input_failure)
    }

    /// `isKeyguardShowing` decides ([`system::lock_state`]). A dump that cannot tell is reported
    /// as unlocked but uncertain, as iOS reports a lock screen WDA calls unlocked.
    async fn lock_state(&mut self) -> Result<LockCheck, Failure> {
        Ok(match system::lock_state(&self.window_dump().await?) {
            LockState::Locked => LockCheck { locked: true, uncertain: false },
            LockState::Unlocked => LockCheck { locked: false, uncertain: false },
            LockState::Uncertain => LockCheck { locked: false, uncertain: true },
        })
    }

    /// The owner of the focused window ([`system::focus_owner`]): SystemUI, a dialog's title or
    /// an app, never unknown while a window has the focus.
    async fn foreground(&mut self) -> Result<Option<String>, Failure> {
        Ok(system::focus_owner(&self.window_dump().await?))
    }
}

impl AndroidOps for AndroidSurface {
    async fn long_press(&mut self, at: (f64, f64), secs: f64) -> Result<(), Failure> {
        self.check_turn()?;
        let ms = to_ms(secs)?;
        let (x, y) = self.to_px(at)?;
        self.client.long_press(x, y, ms).await.map_err(input_failure)
    }

    async fn tap_count(&mut self, at: (f64, f64), count: u32) -> Result<(), Failure> {
        self.check_turn()?;
        if count == 0 {
            return Err(Failure::preflight(ictl_l10n::tr!("点按次数至少为 1", "The tap count must be at least 1")));
        }
        let (x, y) = self.to_px(at)?;
        self.client.tap_count(x, y, count).await.map_err(input_failure)
    }

    async fn tap_sequence(&mut self, points: &[(f64, f64)]) -> Result<(), Failure> {
        self.check_turn()?;
        if points.is_empty() {
            return Err(Failure::preflight(ictl_l10n::tr!("没有要点的点", "There are no points to tap")));
        }
        let px = points.iter().map(|&p| self.to_px(p)).collect::<Result<Vec<_>, _>>()?;
        self.client.tap_sequence(&px).await.map_err(input_failure)
    }

    async fn held_swipe(&mut self, from: (f64, f64), to: (f64, f64), hold: f64, secs: f64) -> Result<(), Failure> {
        self.check_turn()?;
        if !(hold.is_finite() && hold >= 0.0) {
            return Err(Failure::preflight(ictl_l10n::trf!(
                "按住时长不是有效的秒数：{hold}",
                "The hold duration isn't a valid number of seconds: {hold}"
            )));
        }
        if !(secs.is_finite() && secs >= 0.0) {
            return Err(Failure::preflight(ictl_l10n::trf!(
                "滑动时长不是有效的秒数：{secs}",
                "The swipe duration isn't a valid number of seconds: {secs}"
            )));
        }
        let (from, to) = (self.to_px(from)?, self.to_px(to)?);
        let (hold_ms, ms) = ((hold * 1000.0).round() as u64, (secs * 1000.0).round() as u64);
        self.client.held_swipe(from, to, hold_ms, ms).await.map_err(input_failure)
    }

    async fn key(&mut self, keycode: u32) -> Result<(), Failure> {
        self.client.press_keycode(keycode).await.map_err(input_failure)
    }

    /// The focused element and four reads of it: class, `password`, text and hint. v10.6.6
    /// reads an empty field as its hint, and does not serve `showing-hint` as an attribute, so a
    /// text equal to the hint is taken as empty.
    async fn focused_field(&mut self) -> Result<Option<FocusedField>, Failure> {
        let fail = |e: U2Error| {
            Failure::msg(ictl_l10n::trf!("读不到有焦点的元素：{e}", "Cannot read the focused element: {e}"))
        };
        let Some(id) = self.client.find_focused().await.map_err(fail)? else {
            return Ok(None);
        };
        let class = self.client.element_attr(&id, "className").await.map_err(fail)?;
        let password = self.client.element_attr(&id, "password").await.map_err(fail)? == "true";
        let mut text = self.client.element_text(&id).await.map_err(fail)?;
        if !text.is_empty() && text == self.client.element_attr(&id, "hint").await.map_err(fail)? {
            text.clear();
        }
        let kind = tree::field_kind(&class, password).to_string();
        Ok(Some(FocusedField { id, kind, text, password }))
    }

    /// v10.6.6 replaces the text whatever `replace` says, so to add to a field its text is read
    /// first (its hint taken as empty) and the whole sent in one `setText`. A read that fails
    /// sends nothing. A password field is refused before anything is written: its text reads as
    /// the mask (`•••`), which would be written back into the password.
    async fn set_text(&mut self, field_id: &str, text: &str, replace: bool) -> Result<(), Failure> {
        let whole = if replace {
            text.to_string()
        } else {
            let fail = |e: U2Error| {
                Failure::preflight(ictl_l10n::trf!(
                    "读不到输入框里已有的文字，什么都没有输入：{e}",
                    "Cannot read what the field holds, nothing was typed: {e}"
                ))
            };
            if self.client.element_attr(field_id, "password").await.map_err(fail)? == "true" {
                return Err(Failure::preflight(ictl_l10n::tr!(
                    "密码框无法通过 agent 追加文字，没有输入任何内容",
                    "Can't add to a password field through the agent; nothing was typed"
                )));
            }
            let held = self.client.element_text(field_id).await.map_err(fail)?;
            let hint = self.client.element_attr(field_id, "hint").await.map_err(fail)?;
            if held == hint { text.to_string() } else { format!("{held}{text}") }
        };
        self.client.set_value(field_id, &whole, true).await.map_err(input_failure)
    }

    async fn input_text_ascii(&mut self, text: &str) -> Result<(), Failure> {
        ops::check_input_text(text)?;
        if text.is_empty() {
            return Ok(());
        }
        // `input text` types `%s` as a space; a space as it is is split off on older releases.
        let cmd = format!("input text {}", sh_quote(&text.replace(' ', "%s")));
        let chars = u32::try_from(text.len()).unwrap_or(u32::MAX);
        let timeout = SHELL_TIMEOUT.saturating_add(INPUT_TEXT_PER_CHAR.saturating_mul(chars));
        let out = self.adb.shell(&self.target, &cmd, timeout).await.map_err(|e| shell_failure("input text", e))?;
        if out.code != 0 {
            return Err(Failure::action(
                Delivery::Unknown,
                FailureStage::Reply,
                ictl_l10n::trf!(
                    "`input text` 以 {0} 退出：{1}",
                    "`input text` exited with {0}: {1}",
                    out.code,
                    String::from_utf8_lossy(&out.stderr).trim()
                ),
            ));
        }
        Ok(())
    }

    async fn ime_shown(&mut self) -> Result<bool, Failure> {
        let fail = |e: &dyn std::fmt::Display| {
            Failure::msg(ictl_l10n::trf!("读不到键盘状态：{e}", "Cannot read the keyboard state: {e}"))
        };
        let out = self.read_shell(IME_SHOWN_CMD, SHELL_TIMEOUT).await.map_err(|e| fail(&e))?;
        if out.code != 0 {
            return Err(fail(&format!("`{IME_SHOWN_CMD}` exited with {}", out.code)));
        }
        input_shown(&out.text()).ok_or_else(|| fail(&format!("no mInputShown in `{IME_SHOWN_CMD}`")))
    }

    async fn bouncer(&mut self) -> Result<Bouncer, Failure> {
        let xml = self.client.source(SOURCE_TIMEOUT).await.map_err(Failure::msg)?;
        let windows = tree::parse_hierarchy(&xml).map_err(|e| {
            Failure::msg(ictl_l10n::trf!(
                "读不懂 UiAutomator2 的界面树：{e}",
                "Cannot read UiAutomator2's UI tree: {e}"
            ))
        })?;
        Ok(keyguard::bouncer_of(&windows))
    }

    async fn shell(&mut self, cmd: &str, timeout: Duration) -> Result<ShellOutput, Failure> {
        self.adb.shell(&self.target, cmd, timeout).await.map_err(|e| shell_failure(cmd, e))
    }

    /// `pm`'s refusal is passed on in its own words ([`Adb::install`]).
    async fn install(&mut self, apk: &Path) -> Result<(), Failure> {
        self.adb.install(&self.target, apk).await.map_err(|e| match e {
            AdbError::Failed(text) => Failure::msg(text),
            other => Failure::msg(other),
        })
    }

    fn geometry(&self) -> DisplayGeometry {
        self.display.geometry()
    }

    fn device_props(&self) -> &BTreeMap<String, String> {
        &self.props
    }
}

#[cfg(test)]
mod tests;
