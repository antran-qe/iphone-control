//! A real device as the shared loops see it: [`AndroidSurface`] implements
//! [`ictl_behavior::Surface`] over adb and the UiAutomator2 agent.
//!
//! Everything goes out in dp, in the orientation the screen has now. The screen is read again
//! for every [`Surface::screen`] and every [`Surface::tree`], never taken from a cache: a tap from
//! a cached tree compares the tree's screen with the screen now, and a stale one would hide a
//! turn of the phone. A tap or swipe is converted to px with the display of the latest read.
//!
//! Inputs are sent once. A failed one keeps what the agent's client knows of its delivery
//! ([`U2Error::delivery`]) and is never sent again.

use crate::adb::Adb;
use crate::display::{self, Display};
use crate::oem::{self, OemProfile};
use crate::system::{self, LockState};
use crate::tree::{self, MapCtx};
use crate::u2::{U2Client, U2Error};
use ictl_behavior::{Failure, LockCheck, Surface};
use ictl_protocol::{Delivery, FailureStage};
use ictl_ui::{ScreenSize, Tree};
use std::time::Duration;

/// Size, density and the rotation of display 0, in one shell: `wm size` and `wm density` (`wm`
/// is a script that runs `cmd window`), then display 0's logical display info. Measured through
/// this crate: about 60 ms on an emulator and 250 ms on a Pixel 8a; a tree read (0.5 to 0.65 s on
/// the Pixel) runs beside it, so a tree costs about 50 ms more than the agent's `source` alone.
const GEOMETRY_CMD: &str = "cmd window size; cmd window density; dumpsys display | grep -F 'mOverrideDisplayInfo='";
const WINDOW_CMD: &str = "dumpsys window";
const IME_CMD: &str = "settings get secure default_input_method";
/// `dumpsys` and `settings` are quick; this only stops a frozen device from holding a call.
const SHELL_TIMEOUT: Duration = Duration::from_secs(10);
/// How long one read of the UI tree may take.
const SOURCE_TIMEOUT: Duration = Duration::from_secs(10);

/// One Android device driven through the UiAutomator2 agent.
#[derive(Debug)]
pub struct AndroidSurface {
    adb: Adb,
    serial: String,
    client: U2Client,
    /// The display of the latest read: what a tap or swipe is converted to px with.
    display: Display,
    /// The package of the input method: its window is the keyboard.
    ime: Option<String>,
    profile: &'static OemProfile,
}

impl AndroidSurface {
    /// Read the device (its properties, display, keyboard and maker profile) and open a session
    /// with the agent. The agent must already answer: starting it is the caller's
    /// ([`crate::agent::start`], [`crate::agent::wait_ready`]).
    pub async fn connect(adb: Adb, serial: String) -> Result<AndroidSurface, String> {
        let props = adb.getprops(&serial).await.map_err(|e| {
            ictl_l10n::trf!("读不到 {serial} 的系统属性：{e}", "Cannot read the system properties of {serial}: {e}")
        })?;
        let profile = oem::detect(&props);
        let display = read_display(&adb, &serial).await?;
        let ime = read_ime(&adb, &serial).await?;
        let client = U2Client::new(adb.clone(), serial.clone());
        client
            .new_session()
            .await
            .map_err(|e| ictl_l10n::trf!("打不开 UiAutomator2 会话：{e}", "Cannot open a UiAutomator2 session: {e}"))?;
        Ok(AndroidSurface { adb, serial, client, display, ime, profile })
    }

    /// The output of `dumpsys window`.
    async fn window_dump(&self) -> Result<String, Failure> {
        let fail = |e: &dyn std::fmt::Display| {
            Failure::msg(ictl_l10n::trf!("读不到窗口状态：{e}", "Cannot read the window state: {e}"))
        };
        let out = self.adb.shell(&self.serial, WINDOW_CMD, SHELL_TIMEOUT).await.map_err(|e| fail(&e))?;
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

/// The display of `serial` now: size, density and rotation. A rotation that cannot be read is an
/// error, never taken as upright: display 0's logical display info is `null` for a moment before
/// the window manager sets it, and a tap converted with a guessed rotation would land elsewhere.
pub async fn read_display(adb: &Adb, serial: &str) -> Result<Display, String> {
    let out = adb
        .shell(serial, GEOMETRY_CMD, SHELL_TIMEOUT)
        .await
        .map_err(|e| ictl_l10n::trf!("读不到屏幕状态：{e}", "Cannot read the screen state: {e}"))?;
    let text = out.text();
    let rotation = display::parse_rotation(&text).ok_or_else(|| {
        ictl_l10n::tr!(
            "读不到屏幕的旋转方向（dumpsys display 里没有内置屏幕的 mOverrideDisplayInfo）",
            "Cannot read the screen rotation (dumpsys display has no mOverrideDisplayInfo for the built-in display)"
        )
        .to_owned()
    })?;
    // The output holds `wm size`'s and `wm density`'s lines; `parse` finds each by its key.
    Display::parse(&text, &text, rotation)
        .map_err(|e| ictl_l10n::trf!("读不懂屏幕尺寸或密度：{e}", "Cannot read the screen size or density: {e}"))
}

/// The package of the current input method; `None` when none is set.
async fn read_ime(adb: &Adb, serial: &str) -> Result<Option<String>, String> {
    let out = adb
        .shell(serial, IME_CMD, SHELL_TIMEOUT)
        .await
        .map_err(|e| ictl_l10n::trf!("读不到当前输入法：{e}", "Cannot read the current input method: {e}"))?;
    Ok(system::default_ime(&out.text()))
}

/// A failed tap or swipe: its delivery as the client knows it; nothing sent is the connection's
/// fault, anything else is the reply's.
fn input_failure(e: U2Error) -> Failure {
    let delivery = e.delivery();
    let stage = match delivery {
        Delivery::NotSent => FailureStage::Connect,
        Delivery::Sent | Delivery::Unknown => FailureStage::Reply,
    };
    Failure::action(delivery, stage, e)
}

impl Surface for AndroidSurface {
    async fn screen(&mut self) -> Result<ScreenSize, Failure> {
        self.display = read_display(&self.adb, &self.serial).await.map_err(Failure::preflight)?;
        Ok(self.display.screen())
    }

    /// The tree and the display are read side by side, and the tree mapped with that display.
    async fn tree(&mut self) -> Result<Tree, Failure> {
        let (xml, display) = tokio::join!(self.client.source(SOURCE_TIMEOUT), read_display(&self.adb, &self.serial));
        let xml = xml.map_err(Failure::msg)?;
        self.display = display.map_err(Failure::msg)?;
        let ctx = MapCtx {
            display: &self.display,
            ime_package: self.ime.as_deref(),
            dialog_packages: &self.profile.dialog_packages,
        };
        tree::to_tree(&xml, &ctx).map_err(|e| {
            Failure::msg(ictl_l10n::trf!(
                "读不懂 UiAutomator2 的界面树：{e}",
                "Cannot read UiAutomator2's UI tree: {e}"
            ))
        })
    }

    async fn screenshot_png(&mut self) -> Result<Vec<u8>, Failure> {
        self.client.screenshot().await.map_err(Failure::msg)
    }

    async fn tap(&mut self, at: (f64, f64)) -> Result<(), Failure> {
        let (x, y) = self.to_px(at)?;
        self.client.tap(x, y).await.map_err(input_failure)
    }

    async fn swipe(&mut self, from: (f64, f64), to: (f64, f64), secs: f64) -> Result<(), Failure> {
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

#[cfg(test)]
mod tests;
