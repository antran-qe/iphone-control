//! A scripted [`AndroidOps`] for the tests of the Android daemon, behind the `fake` feature.
//!
//! [`FakeDevice`] wraps an [`ictl_behavior::fake::FakeSurface`]: every [`Surface`] method goes to
//! it, so its trees, screenshots, lock states and failures script those. On top:
//!
//! * `focused_field` and `ime_shown` answer from queues ([`FakeDevice::with_focused`],
//!   [`FakeDevice::with_ime`]); once a queue runs out its last answer repeats. No field and no
//!   keyboard when nothing is queued.
//! * `bouncer` answers from a queue too ([`FakeDevice::with_bouncers`]); [`Bouncer::None`] when
//!   nothing is queued. Unlike other reads it is recorded in [`FakeDevice::ops`] as `bouncer`, so
//!   a test can tell that it was read before an input was sent.
//! * `shell` answers with the output of the first [`FakeDevice::with_shell`] rule whose prefix
//!   starts the command. A rule is used up when a later rule has the same prefix, so rules for
//!   one prefix are a queue whose last one repeats. A command no rule matches prints nothing and
//!   exits 0.
//! * [`FakeDevice::fail_op`] makes the next call of an operation fail; several for one operation
//!   fail the calls that follow, in order.
//! * Every action (`tap`, `swipe`, `long_press`, `tap_count`, `tap_sequence`, `held_swipe`,
//!   `key`, `set_text`, `input_text_ascii`, `shell`, `install`) is recorded in [`FakeDevice::ops`], in call order,
//!   failed ones included: the call was made. Reads are not recorded.
//! * Where reads were last told to go ([`FakeDevice::set_read_target`]) is kept for
//!   [`FakeDevice::read_target`]; it changes nothing else.

use crate::adb::AdbTarget;
use crate::keyguard::Bouncer;
use crate::ops::{AndroidOps, FocusedField, ShellOutput, check_input_text};
use ictl_behavior::fake::FakeSurface;
use ictl_behavior::{Failure, LockCheck, Surface};
use ictl_types::DisplayGeometry;
use ictl_ui::{ScreenSize, Tree};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::Path;
use std::time::Duration;

/// The operations [`FakeDevice::fail_op`] knows.
const OPS: [&str; 13] = [
    "tap",
    "swipe",
    "long_press",
    "tap_count",
    "tap_sequence",
    "held_swipe",
    "key",
    "focused_field",
    "set_text",
    "input_text_ascii",
    "ime_shown",
    "shell",
    "install",
];

/// What `stdout` and exit code 0 make: a command that printed `stdout` and worked.
pub fn stdout(text: &str) -> ShellOutput {
    ShellOutput { stdout: text.as_bytes().to_vec(), stderr: Vec::new(), code: 0 }
}

pub struct FakeDevice {
    surface: FakeSurface,
    geometry: DisplayGeometry,
    props: BTreeMap<String, String>,
    focused: VecDeque<Option<FocusedField>>,
    last_focused: Option<FocusedField>,
    imes: VecDeque<bool>,
    last_ime: bool,
    bouncers: VecDeque<Result<Bouncer, Failure>>,
    last_bouncer: Result<Bouncer, Failure>,
    shells: Vec<(String, ShellOutput)>,
    failures: HashMap<&'static str, VecDeque<Failure>>,
    ops: Vec<String>,
    alive: bool,
    read_target: Option<AdbTarget>,
}

impl FakeDevice {
    /// A device with an upright screen of `screen` dp and nothing scripted. Its geometry is that
    /// screen at rotation 0.
    pub fn new(screen: ScreenSize) -> Self {
        let geometry = DisplayGeometry {
            id: format!("{}x{}r0", screen.width, screen.height),
            width: screen.width,
            height: screen.height,
            rotation: 0,
        };
        Self {
            surface: FakeSurface::new(screen),
            geometry,
            props: BTreeMap::new(),
            focused: VecDeque::new(),
            last_focused: None,
            imes: VecDeque::new(),
            last_ime: false,
            bouncers: VecDeque::new(),
            last_bouncer: Ok(Bouncer::None),
            shells: Vec::new(),
            failures: HashMap::new(),
            ops: Vec::new(),
            alive: true,
            read_target: None,
        }
    }

    /// Script the wrapped surface with its own builders.
    pub fn with_surface(mut self, script: impl FnOnce(FakeSurface) -> FakeSurface) -> Self {
        self.surface = script(self.surface);
        self
    }

    /// The geometry [`AndroidOps::geometry`] gives.
    pub fn with_geometry(mut self, geometry: DisplayGeometry) -> Self {
        self.geometry = geometry;
        self
    }

    /// Replaces the geometry [`AndroidOps::geometry`] gives, as a rotation of the screen does between two reads.
    pub fn set_geometry(&mut self, geometry: DisplayGeometry) {
        self.geometry = geometry;
    }

    /// The system properties [`AndroidOps::device_props`] gives.
    pub fn with_props<'a>(mut self, props: impl IntoIterator<Item = (&'a str, &'a str)>) -> Self {
        self.props.extend(props.into_iter().map(|(k, v)| (k.to_string(), v.to_string())));
        self
    }

    /// Queue the answers of `focused_field()`; the last one repeats.
    pub fn with_focused(mut self, fields: impl IntoIterator<Item = Option<FocusedField>>) -> Self {
        self.focused.extend(fields);
        self
    }

    /// Queue the answers of `bouncer()`; the last one repeats, a failure included.
    pub fn with_bouncers(mut self, reads: impl IntoIterator<Item = Result<Bouncer, Failure>>) -> Self {
        self.bouncers.extend(reads);
        self
    }

    /// Answer a `shell` command that starts with `cmd_prefix` with `output`.
    pub fn with_shell(mut self, cmd_prefix: &str, output: ShellOutput) -> Self {
        self.shells.push((cmd_prefix.to_string(), output));
        self
    }

    /// Queue the answers of `ime_shown()`; the last one repeats.
    pub fn with_ime(mut self, shown: impl IntoIterator<Item = bool>) -> Self {
        self.imes.extend(shown);
        self
    }

    /// Make the next call of the operation `name` (an [`AndroidOps`] method, `tap` or `swipe`)
    /// that has no failure yet fail with `failure`.
    ///
    /// # Panics
    /// When `name` is not one of those operations.
    pub fn fail_op(mut self, name: &str, failure: Failure) -> Self {
        let name = OPS.iter().find(|op| **op == name).unwrap_or_else(|| panic!("no operation {name:?}"));
        self.failures.entry(name).or_default().push_back(failure);
        self
    }

    /// Whether the agent's `/status` answers (`AndroidSurface::alive`): it does unless this says `false`.
    pub fn with_alive(mut self, alive: bool) -> Self {
        self.alive = alive;
        self
    }

    /// What [`Self::with_alive`] set: whether the agent answers. A read, not recorded in [`Self::ops`].
    pub fn alive(&self) -> bool {
        self.alive
    }

    /// Where reads go from now on, as `AndroidSurface::set_read_target` is told: only kept.
    pub fn set_read_target(&mut self, read: Option<AdbTarget>) {
        self.read_target = read;
    }

    /// What [`Self::set_read_target`] was last told; `None` before it was.
    pub fn read_target(&self) -> Option<&AdbTarget> {
        self.read_target.as_ref()
    }

    /// Every action so far, in call order, failed ones included: `tap(x,y)`,
    /// `swipe(x,y -> x,y, secs)`, `long_press(x,y, secs)`, `tap_count(x,y, count)`,
    /// `tap_sequence(x,y x,y ...)`, `held_swipe(x,y -> x,y, hold secs, secs)`, `key(code)`,
    /// `set_text(id, "text", replace)`, `input_text_ascii("text")`, `shell(cmd)`, `install(path)`.
    pub fn ops(&self) -> Vec<String> {
        self.ops.clone()
    }

    /// The wrapped surface: its call counts and input attempts.
    pub fn surface(&self) -> &FakeSurface {
        &self.surface
    }

    /// The failure scripted for this call of `name`, if any.
    fn scripted(&mut self, name: &str) -> Result<(), Failure> {
        match self.failures.get_mut(name).and_then(VecDeque::pop_front) {
            Some(failure) => Err(failure),
            None => Ok(()),
        }
    }

    /// Record an action, then fail it as scripted.
    fn act(&mut self, name: &str, op: String) -> Result<(), Failure> {
        self.ops.push(op);
        self.scripted(name)
    }

    fn shell_output(&mut self, cmd: &str) -> ShellOutput {
        let Some(at) = self.shells.iter().position(|(prefix, _)| cmd.starts_with(prefix.as_str())) else {
            return stdout("");
        };
        let later = self.shells[at + 1..].iter().any(|(prefix, _)| *prefix == self.shells[at].0);
        if later { self.shells.remove(at).1 } else { self.shells[at].1.clone() }
    }
}

fn next<T: Clone>(queue: &mut VecDeque<T>, last: &mut T) -> T {
    if let Some(v) = queue.pop_front() {
        *last = v;
    }
    last.clone()
}

impl Surface for FakeDevice {
    async fn screen(&mut self) -> Result<ScreenSize, Failure> {
        self.surface.screen().await
    }

    async fn tree(&mut self) -> Result<Tree, Failure> {
        self.surface.tree().await
    }

    async fn screenshot_png(&mut self) -> Result<Vec<u8>, Failure> {
        self.surface.screenshot_png().await
    }

    async fn tap(&mut self, at: (f64, f64)) -> Result<(), Failure> {
        self.act("tap", format!("tap({},{})", at.0, at.1))?;
        self.surface.tap(at).await
    }

    async fn swipe(&mut self, from: (f64, f64), to: (f64, f64), secs: f64) -> Result<(), Failure> {
        self.act("swipe", format!("swipe({},{} -> {},{}, {secs})", from.0, from.1, to.0, to.1))?;
        self.surface.swipe(from, to, secs).await
    }

    async fn lock_state(&mut self) -> Result<LockCheck, Failure> {
        self.surface.lock_state().await
    }

    async fn foreground(&mut self) -> Result<Option<String>, Failure> {
        self.surface.foreground().await
    }
}

impl AndroidOps for FakeDevice {
    async fn long_press(&mut self, at: (f64, f64), secs: f64) -> Result<(), Failure> {
        self.act("long_press", format!("long_press({},{}, {secs})", at.0, at.1))
    }

    async fn tap_count(&mut self, at: (f64, f64), count: u32) -> Result<(), Failure> {
        self.act("tap_count", format!("tap_count({},{}, {count})", at.0, at.1))
    }

    async fn tap_sequence(&mut self, points: &[(f64, f64)]) -> Result<(), Failure> {
        let list: Vec<String> = points.iter().map(|(x, y)| format!("{x},{y}")).collect();
        self.act("tap_sequence", format!("tap_sequence({})", list.join(" ")))
    }

    async fn held_swipe(&mut self, from: (f64, f64), to: (f64, f64), hold: f64, secs: f64) -> Result<(), Failure> {
        self.act("held_swipe", format!("held_swipe({},{} -> {},{}, hold {hold}, {secs})", from.0, from.1, to.0, to.1))
    }

    async fn key(&mut self, keycode: u32) -> Result<(), Failure> {
        self.act("key", format!("key({keycode})"))
    }

    async fn focused_field(&mut self) -> Result<Option<FocusedField>, Failure> {
        self.scripted("focused_field")?;
        Ok(next(&mut self.focused, &mut self.last_focused))
    }

    async fn set_text(&mut self, field_id: &str, text: &str, replace: bool) -> Result<(), Failure> {
        self.act("set_text", format!("set_text({field_id}, {text:?}, {replace})"))
    }

    /// Refuses what the real device refuses before sending, after recording the call.
    async fn input_text_ascii(&mut self, text: &str) -> Result<(), Failure> {
        self.act("input_text_ascii", format!("input_text_ascii({text:?})"))?;
        check_input_text(text)
    }

    async fn ime_shown(&mut self) -> Result<bool, Failure> {
        self.scripted("ime_shown")?;
        Ok(next(&mut self.imes, &mut self.last_ime))
    }

    async fn bouncer(&mut self) -> Result<Bouncer, Failure> {
        self.ops.push("bouncer".to_string());
        next(&mut self.bouncers, &mut self.last_bouncer)
    }

    async fn shell(&mut self, cmd: &str, _timeout: Duration) -> Result<ShellOutput, Failure> {
        self.act("shell", format!("shell({cmd})"))?;
        Ok(self.shell_output(cmd))
    }

    async fn install(&mut self, apk: &Path) -> Result<(), Failure> {
        self.act("install", format!("install({})", apk.display()))
    }

    fn geometry(&self) -> DisplayGeometry {
        self.geometry.clone()
    }

    fn device_props(&self) -> &BTreeMap<String, String> {
        &self.props
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::{BACK, WAKEUP};
    use ictl_behavior::fake::Method;
    use ictl_protocol::{Delivery, FailureStage};

    const SCREEN: ScreenSize = ScreenSize { width: 400.0, height: 800.0 };

    fn field(text: &str) -> FocusedField {
        FocusedField { id: "f1".into(), kind: "TextField".into(), text: text.into(), password: false }
    }

    #[tokio::test]
    async fn fake_records_ops_in_order() {
        let sent = Failure::action(Delivery::Sent, FailureStage::Reply, "lost");
        let mut d = FakeDevice::new(SCREEN)
            .with_focused([None, Some(field("wi"))])
            .with_ime([false, true])
            .with_shell("pm list packages", stdout("package:a\n"))
            .with_shell("pm list packages", stdout("package:a\npackage:b\n"))
            .with_shell("wm dismiss-keyguard", ShellOutput { stdout: Vec::new(), stderr: b"no".to_vec(), code: 1 })
            .fail_op("set_text", sent.clone())
            .with_props([("ro.build.version.release", "16")]);

        d.key(WAKEUP).await.unwrap();
        assert_eq!(d.shell("wm dismiss-keyguard", Duration::from_secs(1)).await.unwrap().code, 1);
        assert_eq!(d.focused_field().await.unwrap(), None);
        assert_eq!(d.focused_field().await.unwrap(), Some(field("wi")));
        assert_eq!(d.focused_field().await.unwrap(), Some(field("wi")), "the last one repeats");
        assert!(!d.ime_shown().await.unwrap());
        assert!(d.ime_shown().await.unwrap());
        assert!(d.ime_shown().await.unwrap());
        assert_eq!(d.set_text("f1", "fi", false).await.unwrap_err(), sent);
        d.set_text("f1", "fi", false).await.unwrap();
        d.tap((10.0, 20.5)).await.unwrap();
        d.tap_count((10.0, 20.0), 2).await.unwrap();
        d.long_press((1.0, 2.0), 1.5).await.unwrap();
        d.swipe((1.0, 2.0), (3.0, 4.0), 0.3).await.unwrap();
        d.key(BACK).await.unwrap();
        let first = d.shell("pm list packages -3", Duration::from_secs(1)).await.unwrap();
        let second = d.shell("pm list packages", Duration::from_secs(1)).await.unwrap();
        let third = d.shell("pm list packages", Duration::from_secs(1)).await.unwrap();
        assert_eq!((first.text(), second.text()), ("package:a\n".into(), "package:a\npackage:b\n".into()));
        assert_eq!(third, second, "the last rule for a prefix repeats");
        assert_eq!(d.shell("getprop", Duration::from_secs(1)).await.unwrap(), stdout(""));
        d.input_text_ascii("abc").await.unwrap();
        let refused = d.input_text_ascii("chào").await.unwrap_err();
        assert_eq!(refused.action.unwrap().stage, FailureStage::Preflight);
        d.install(Path::new("/tmp/app.apk")).await.unwrap();

        assert_eq!(
            d.ops(),
            [
                "key(224)",
                "shell(wm dismiss-keyguard)",
                r#"set_text(f1, "fi", false)"#,
                r#"set_text(f1, "fi", false)"#,
                "tap(10,20.5)",
                "tap_count(10,20, 2)",
                "long_press(1,2, 1.5)",
                "swipe(1,2 -> 3,4, 0.3)",
                "key(4)",
                "shell(pm list packages -3)",
                "shell(pm list packages)",
                "shell(pm list packages)",
                "shell(getprop)",
                r#"input_text_ascii("abc")"#,
                r#"input_text_ascii("chào")"#,
                "install(/tmp/app.apk)",
            ]
        );
        // Taps and swipes went on to the surface; reads are not recorded.
        assert_eq!(d.surface().calls(Method::Tap), 1);
        assert_eq!(d.surface().calls(Method::Swipe), 1);
        assert_eq!(d.device_props().get("ro.build.version.release").map(String::as_str), Some("16"));
        assert_eq!(d.geometry().rotation, 0);
    }

    #[tokio::test]
    async fn a_scripted_tap_failure_stops_before_the_surface() {
        let mut d = FakeDevice::new(SCREEN)
            .fail_op("tap", Failure::action(Delivery::Sent, FailureStage::Reply, "lost"))
            .with_surface(|s| s.with_locks([LockCheck { locked: true, uncertain: false }]));
        assert_eq!(d.tap((1.0, 1.0)).await.unwrap_err().message, "lost");
        d.tap((2.0, 2.0)).await.unwrap();
        assert_eq!(d.ops(), ["tap(1,1)", "tap(2,2)"]);
        assert_eq!(d.surface().taps(), [(2.0, 2.0)]);
        assert!(d.lock_state().await.unwrap().locked);
    }

    #[tokio::test]
    async fn fake_records_drags_and_tap_sequences() {
        let mut d = FakeDevice::new(SCREEN)
            .fail_op("held_swipe", Failure::action(Delivery::Unknown, FailureStage::Reply, "lost"));
        assert_eq!(d.held_swipe((1.0, 2.0), (3.0, 4.5), 0.5, 0.3).await.unwrap_err().message, "lost");
        d.held_swipe((1.0, 2.0), (3.0, 4.5), 0.5, 0.3).await.unwrap();
        d.tap_sequence(&[(1.0, 2.0), (3.5, 4.0)]).await.unwrap();
        assert_eq!(
            d.ops(),
            [
                "held_swipe(1,2 -> 3,4.5, hold 0.5, 0.3)",
                "held_swipe(1,2 -> 3,4.5, hold 0.5, 0.3)",
                "tap_sequence(1,2 3.5,4)",
            ]
        );
        assert!(d.surface().inputs().is_empty(), "not the surface's taps or swipes");
    }

    #[tokio::test]
    async fn fake_bouncer_is_a_queue_whose_last_read_repeats() {
        use crate::keyguard::PinPad;
        let pin = Bouncer::Pin(PinPad { dots: 0, ready: true });
        let mut d = FakeDevice::new(SCREEN);
        assert_eq!(d.bouncer().await, Ok(Bouncer::None), "nothing queued");
        let mut d =
            FakeDevice::new(SCREEN).with_bouncers([Ok(pin.clone()), Err(Failure::msg("lost")), Ok(Bouncer::None)]);
        assert_eq!(d.bouncer().await, Ok(pin));
        assert_eq!(d.bouncer().await.unwrap_err().message, "lost");
        assert_eq!(d.bouncer().await, Ok(Bouncer::None));
        assert_eq!(d.bouncer().await, Ok(Bouncer::None));
        assert_eq!(d.ops(), ["bouncer"; 4]);
    }

    #[test]
    #[should_panic(expected = "no operation")]
    fn an_unknown_operation_cannot_fail() {
        let _ = FakeDevice::new(SCREEN).fail_op("tapp", Failure::msg("x"));
    }
}
