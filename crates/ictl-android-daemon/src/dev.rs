//! The device the tools act through ([`Dev`]): the agent's [`AndroidSurface`] or, in this crate's tests, a scripted
//! `ictl_android::fake::FakeDevice`. One type, so the tools take it whichever it is.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use ictl_android::adb::AdbTarget;
use ictl_android::keyguard::Bouncer;
use ictl_android::ops::{AndroidOps, FocusedField, ShellOutput};
use ictl_android::surface::AndroidSurface;
use ictl_behavior::{Failure, LockCheck, Surface};
use ictl_types::DisplayGeometry;
use ictl_ui::{ScreenSize, Tree};

#[cfg_attr(test, allow(clippy::large_enum_variant, reason = "the fake is boxed, and exists in tests alone"))]
pub(crate) enum Dev {
    /// The agent's surface, in its session
    Agent(AndroidSurface),
    #[cfg(test)]
    Fake(Box<ictl_android::fake::FakeDevice>),
}

/// `$body` with `$d` bound to the device, whichever it is
macro_rules! each {
    ($dev:expr, $d:ident => $body:expr) => {
        match $dev {
            Dev::Agent($d) => $body,
            #[cfg(test)]
            Dev::Fake($d) => $body,
        }
    };
}

impl Dev {
    /// Whether the agent works ([`AndroidSurface::alive`], through its own session); a fake as it was scripted
    /// (`FakeDevice::with_alive`, true unless told otherwise)
    pub(crate) async fn alive(&self) -> bool {
        match self {
            Dev::Agent(s) => s.alive().await,
            #[cfg(test)]
            Dev::Fake(f) => f.alive(),
        }
    }

    /// Where reads go from now on ([`AndroidSurface::set_read_target`]: the cable while the agent runs over Wi-Fi);
    /// a fake keeps it to be asked (`FakeDevice::read_target`)
    pub(crate) fn set_read_target(&mut self, read: Option<AdbTarget>) {
        each!(self, d => d.set_read_target(read))
    }

    /// The scripted device of a test
    #[cfg(test)]
    pub(crate) fn fake(&mut self) -> &mut ictl_android::fake::FakeDevice {
        match self {
            Dev::Fake(f) => f,
            Dev::Agent(_) => panic!("not a fake device"),
        }
    }
}

impl Surface for Dev {
    async fn screen(&mut self) -> Result<ScreenSize, Failure> {
        each!(self, d => d.screen().await)
    }

    async fn tree(&mut self) -> Result<Tree, Failure> {
        each!(self, d => d.tree().await)
    }

    async fn screenshot_png(&mut self) -> Result<Vec<u8>, Failure> {
        each!(self, d => d.screenshot_png().await)
    }

    async fn tap(&mut self, at: (f64, f64)) -> Result<(), Failure> {
        each!(self, d => d.tap(at).await)
    }

    async fn swipe(&mut self, from: (f64, f64), to: (f64, f64), secs: f64) -> Result<(), Failure> {
        each!(self, d => d.swipe(from, to, secs).await)
    }

    async fn lock_state(&mut self) -> Result<LockCheck, Failure> {
        each!(self, d => d.lock_state().await)
    }

    async fn foreground(&mut self) -> Result<Option<String>, Failure> {
        each!(self, d => d.foreground().await)
    }
}

impl AndroidOps for Dev {
    async fn long_press(&mut self, at: (f64, f64), secs: f64) -> Result<(), Failure> {
        each!(self, d => d.long_press(at, secs).await)
    }

    async fn tap_count(&mut self, at: (f64, f64), count: u32) -> Result<(), Failure> {
        each!(self, d => d.tap_count(at, count).await)
    }

    async fn tap_sequence(&mut self, points: &[(f64, f64)]) -> Result<(), Failure> {
        each!(self, d => d.tap_sequence(points).await)
    }

    async fn held_swipe(&mut self, from: (f64, f64), to: (f64, f64), hold: f64, secs: f64) -> Result<(), Failure> {
        each!(self, d => d.held_swipe(from, to, hold, secs).await)
    }

    async fn key(&mut self, keycode: u32) -> Result<(), Failure> {
        each!(self, d => d.key(keycode).await)
    }

    async fn focused_field(&mut self) -> Result<Option<FocusedField>, Failure> {
        each!(self, d => d.focused_field().await)
    }

    async fn set_text(&mut self, field_id: &str, text: &str, replace: bool) -> Result<(), Failure> {
        each!(self, d => d.set_text(field_id, text, replace).await)
    }

    async fn input_text_ascii(&mut self, text: &str) -> Result<(), Failure> {
        each!(self, d => d.input_text_ascii(text).await)
    }

    async fn ime_shown(&mut self) -> Result<bool, Failure> {
        each!(self, d => d.ime_shown().await)
    }

    async fn bouncer(&mut self) -> Result<Bouncer, Failure> {
        each!(self, d => d.bouncer().await)
    }

    async fn shell(&mut self, cmd: &str, timeout: Duration) -> Result<ShellOutput, Failure> {
        each!(self, d => d.shell(cmd, timeout).await)
    }

    async fn install(&mut self, apk: &Path) -> Result<(), Failure> {
        each!(self, d => d.install(apk).await)
    }

    fn geometry(&self) -> DisplayGeometry {
        each!(self, d => d.geometry())
    }

    fn device_props(&self) -> &BTreeMap<String, String> {
        each!(self, d => d.device_props())
    }
}
