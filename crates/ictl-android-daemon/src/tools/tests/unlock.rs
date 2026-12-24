//! The saved PIN before a tool acts or looks ([`crate::unlock`]), through the request pipeline against a scripted
//! device whose keyguard shows a PIN bouncer ([`FakeDevice::with_bouncers`]). The PINs are the fakes' own, never a
//! real one.

use std::cell::RefCell;
use std::fmt::Write as _;
use std::sync::{Arc, Mutex, Once};

use ictl_android::fake::{FakeDevice, stdout};
use ictl_android::identity::DeviceId;
use ictl_android::keyguard::{Bouncer, PinPad};
use ictl_android::ops::ShellOutput;
use ictl_behavior::fake::Method;
use ictl_behavior::{Failure, LockCheck};
use ictl_protocol::{Delivery, FailureStage, Request, Response};

use crate::core::CallCtx;
use crate::dispatch::tests::{EMULATOR, PREFLIGHT, Rig, device, error, rig, text};
use crate::secrets::Secrets;

const LOCKED: LockCheck = LockCheck { locked: true, uncertain: false };
const UNLOCKED: LockCheck = LockCheck { locked: false, uncertain: false };
const RIGHT: &str = "1234";
const WRONG: &str = "9999";
const UNLOCK_NOTE: &str = " (the phone was locked and was unlocked first, which took ";
const USER_STATE: &str = "am get-started-user-state 0";
const KEYEVENT: &str = "shell(input keyevent ";
const WAKE: &str = "key(224)";
const DISMISS: &str = "shell(wm dismiss-keyguard)";

fn tap() -> Request {
    Request::Tap { x: 10.0, y: 20.0, count: 1 }
}

async fn call(r: &Rig, req: Request) -> Response {
    r.call(req, CallCtx::default()).await
}

fn id() -> DeviceId {
    DeviceId::parse(EMULATOR).unwrap()
}

/// Saves `pin` as the passcode of the device the rig controls, as `iphone-control passcode set` would
fn save(r: &Rig, pin: &str) {
    let file = Secrets::new(&r.d.cfg.root).passcode_file(&id());
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, pin).unwrap();
}

fn flag(r: &Rig) -> ictl_unlock::DeviceFlag {
    Secrets::new(&r.d.cfg.root).flag(&id())
}

fn pad(dots: usize) -> Result<Bouncer, Failure> {
    Ok(Bouncer::Pin(PinPad { dots, ready: true }))
}

/// A phone unlocked since it started, whose PIN bouncer comes up empty and shows one more digit at each later read,
/// up to four; its lock states `locks`
fn pin_phone(locks: &[LockCheck]) -> FakeDevice {
    let locks = locks.to_vec();
    device()
        .with_shell(USER_STATE, stdout("RUNNING_UNLOCKED\n"))
        .with_bouncers((0..=4).map(pad))
        .with_surface(|s| s.with_locks(locks))
}

/// The keys sent to the lock screen, in order
fn keyevents(ops: &[String]) -> Vec<&str> {
    ops.iter().filter(|o| o.starts_with(KEYEVENT)).map(String::as_str).collect()
}

fn at(ops: &[String], op: &str) -> usize {
    ops.iter().position(|o| o == op).unwrap_or_else(|| panic!("no {op} in {ops:?}"))
}

#[tokio::test(start_paused = true)]
async fn saved_pin_unlocks_then_taps() {
    let r = rig(pin_phone(&[LOCKED, UNLOCKED])).await;
    save(&r, RIGHT);
    let tapped = text(call(&r, tap()).await);
    assert!(tapped.starts_with(&format!("Tapped (10,20){UNLOCK_NOTE}")), "{tapped}");
    let ops = r.ops().await;
    assert_eq!(
        keyevents(&ops),
        [
            "shell(input keyevent 8)",
            "shell(input keyevent 9)",
            "shell(input keyevent 10)",
            "shell(input keyevent 11)",
            "shell(input keyevent 66)"
        ],
        "one key a command, then Enter: {ops:?}"
    );
    assert!(!ops.iter().any(|o| o == DISMISS), "no dismiss: {ops:?}");
    let first_key = ops.iter().position(|o| o.starts_with(KEYEVENT)).unwrap();
    assert!(at(&ops, WAKE) < first_key && at(&ops, "bouncer") < first_key, "woken, the bouncer read first: {ops:?}");
    assert_eq!(ops.last().map(String::as_str), Some("tap_count(10,20, 1)"));
    assert!(!flag(&r).is_disabled(), "unlocked: the record removed");
    assert!(r.d.inner.lock().await.unlock.unlocked_at.is_some());
}

#[tokio::test(start_paused = true)]
async fn no_saved_pin_is_refused_as_before() {
    let r = rig(device().with_surface(|s| s.with_locks([LOCKED, LOCKED]))).await;
    let (message, failure) = error(call(&r, tap()).await);
    assert_eq!(failure, PREFLIGHT);
    assert!(message.contains("iphone-control passcode set"), "{message}");
    assert_eq!(r.ops().await, [WAKE, DISMISS], "woken and dismissed as before, no key sent");
}

#[tokio::test(start_paused = true)]
async fn disabled_device_is_not_unlocked() {
    let r = rig(pin_phone(&[LOCKED])).await;
    save(&r, RIGHT);
    flag(&r).disable("t").unwrap();
    let (message, failure) = error(call(&r, tap()).await);
    assert_eq!(failure, PREFLIGHT);
    assert!(message.contains("iphone-control unlock-reset"), "{message}");
    assert!(r.ops().await.is_empty(), "not woken, no key sent");
    assert!(flag(&r).is_disabled(), "still off");
}

#[tokio::test(start_paused = true)]
async fn wrong_pin_refuses_then_cools_down() {
    let r = rig(pin_phone(&[LOCKED])).await;
    save(&r, WRONG);
    let (message, failure) = error(call(&r, tap()).await);
    assert_eq!(failure, PREFLIGHT);
    assert!(message.contains("iphone-control passcode set"), "{message}");
    assert!(message.contains("iphone-control unlock-reset"), "{message}");
    let ops = r.ops().await;
    assert_eq!(keyevents(&ops).len(), 5, "four digits and Enter, once: {ops:?}");
    assert!(flag(&r).is_disabled(), "the record kept");
    assert!(r.d.inner.lock().await.unlock.passcode_at.is_some());
    assert_eq!(r.d.told.lock().unwrap().len(), 1, "auto-unlock off told once the request was answered");
    // a moment later: refused at once, nothing sent at all
    let (_, failure) = error(call(&r, tap()).await);
    assert_eq!(failure, PREFLIGHT);
    assert_eq!(r.ops().await, ops, "nothing sent again");
}

thread_local! {
    /// Where [`Capture`] writes what is logged on this thread, while a test asks for it ([`capture`])
    static CAPTURED: RefCell<Option<Arc<Mutex<String>>>> = const { RefCell::new(None) };
}

/// The process's `tracing` subscriber in these tests: every field of every event and span logged on a thread that
/// asked for it ([`capture`]), as text. Global, not scoped to the thread (`set_default`): a callsite first hit by a
/// test running beside it would keep the interest it got then, and this test would see nothing
struct Capture;

struct Fields<'a>(&'a mut String);

impl tracing::field::Visit for Fields<'_> {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        let _ = writeln!(self.0, "{}={value:?}", field.name());
    }
}

impl Capture {
    fn write(f: impl FnOnce(&mut Fields<'_>)) {
        CAPTURED.with(|c| {
            if let Some(buf) = c.borrow().as_ref() {
                f(&mut Fields(&mut buf.lock().unwrap()));
            }
        });
    }
}

impl tracing::Subscriber for Capture {
    fn enabled(&self, _metadata: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        Capture::write(|f| span.record(f));
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _span: &tracing::span::Id, values: &tracing::span::Record<'_>) {
        Capture::write(|f| values.record(f));
    }
    fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        Capture::write(|f| event.record(f));
    }
    fn enter(&self, _span: &tracing::span::Id) {}
    fn exit(&self, _span: &tracing::span::Id) {}
}

/// What is logged on this thread from now on (the test's runtime is this thread alone)
pub(crate) fn capture() -> Arc<Mutex<String>> {
    static INSTALLED: Once = Once::new();
    INSTALLED.call_once(|| tracing::subscriber::set_global_default(Capture).expect("no other global subscriber"));
    let buf = Arc::new(Mutex::new(String::new()));
    CAPTURED.with(|c| *c.borrow_mut() = Some(buf.clone()));
    buf
}

/// Review focus 5: the key of the third digit fails, its shell saying the command; neither the PIN nor the command
/// reaches the answer or the log
#[tokio::test(start_paused = true)]
async fn no_digit_in_any_answer_or_log() {
    let logs = capture();
    let failed = ShellOutput { stdout: Vec::new(), stderr: b"input keyevent 9: error".to_vec(), code: 1 };
    let r = rig(pin_phone(&[LOCKED]).with_shell("input keyevent 9", failed)).await;
    save(&r, "5728");
    let answer = format!("{:?}", call(&r, tap()).await);
    let ops = r.ops().await;
    assert_eq!(
        keyevents(&ops),
        ["shell(input keyevent 12)", "shell(input keyevent 14)", "shell(input keyevent 9)"],
        "nothing sent after the failed key: {ops:?}"
    );
    assert!(answer.contains("Error"), "refused: {answer}");
    let logs = logs.lock().unwrap().clone();
    assert!(!logs.is_empty(), "the log was captured");
    for (what, said) in [("answer", &answer), ("log", &logs)] {
        assert!(!said.contains("5728"), "the PIN in the {what}: {said}");
        assert!(!said.contains("keyevent"), "the command in the {what}: {said}");
    }
}

/// A key whose command fails before the record is written: refused with a fixed message, the failure's own words
/// (the command) not passed on, and no unlock-reset asked for (nothing was disabled)
#[tokio::test(start_paused = true)]
async fn a_failed_key_is_not_quoted() {
    let quoted =
        |cmd: &str| Failure::action(Delivery::Unknown, FailureStage::Reply, format!("The command `{cmd}` failed"));
    let phone = pin_phone(&[LOCKED]).fail_op("shell", quoted(USER_STATE)).fail_op("shell", quoted("input keyevent 8"));
    let r = rig(phone).await;
    save(&r, RIGHT);
    let (message, failure) = error(call(&r, tap()).await);
    assert_eq!(failure, PREFLIGHT);
    assert!(!message.contains("keyevent") && !message.contains("The command"), "{message}");
    assert!(!message.contains("unlock-reset"), "nothing was disabled: {message}");
    assert_eq!(keyevents(&r.ops().await).len(), 1, "nothing after the failed key");
    assert!(!flag(&r).is_disabled());
}

#[tokio::test(start_paused = true)]
async fn look_tools_unlock_too() {
    let blue = ictl_imaging::solid_png_for_test(400, 800, [30, 120, 210, 255]);
    let r = rig(pin_phone(&[LOCKED, UNLOCKED]).with_surface(|s| s.with_pngs([blue]))).await;
    save(&r, RIGHT);
    let caption = match call(&r, Request::Screenshot { region: None, max_age_ms: 0 }).await {
        Response::Image { caption, .. } => caption,
        other => panic!("not a picture: {other:?}"),
    };
    assert!(caption.contains(UNLOCK_NOTE), "{caption}");
    let ops = r.ops().await;
    assert_eq!(keyevents(&ops).len(), 5, "{ops:?}");
    assert!(!ops.iter().any(|o| o == DISMISS), "{ops:?}");
    let shots = r.d.inner.lock().await.surface().expect("a device").fake().surface().calls(Method::Screenshot);
    assert_eq!(shots, 1);
}
