//! The request pipeline against a scripted device ([`FakeDevice`]) and tasks kept in memory: no adb server, no device

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ictl_android::fake::{FakeDevice, stdout};
use ictl_android::identity::DeviceId;
use ictl_behavior::Swiped;
use ictl_protocol::{ActionFailure, Data, Delivery, DeviceState, FailureStage, Request, Response, instance};
use ictl_tasks::Task;
use ictl_ui::{ScreenSize, Tree};

use crate::core::{CallCtx, Current, Daemon};
use crate::dev::Dev;
use crate::supervise::Conn;
use crate::{Config, devices};

pub(crate) const SCREEN: ScreenSize = ScreenSize { width: 400.0, height: 800.0 };
pub(crate) const EMULATOR: &str = "emulator:Pixel_9a";
const LAUNCHER: &str = "com.google.android.apps.nexuslauncher";
const WAIT: Duration = Duration::from_secs(5);
/// A read of the screen's state (`mWakefulness`), as [`FakeDevice::ops`] records it
pub(crate) const SCREEN_STATE: &str = "shell(dumpsys power)";
pub(crate) const PREFLIGHT: Option<ActionFailure> =
    Some(ActionFailure { delivery: Delivery::NotSent, stage: FailureStage::Preflight });

/// A local port nothing listens on: nothing here reaches an adb server
fn closed_port() -> std::net::SocketAddr {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap()
}

fn config(root: &Path) -> Config {
    Config {
        data_dir: root.join("data"),
        root: root.join("data"),
        instance: None,
        instance_id: instance::DEFAULT_ID.into(),
        registry: root.join("instances"),
        anchor: None,
        socket: root.join("ctl.sock"),
        device: None,
        agent_apks: (root.join("server.apk"), root.join("test.apk")),
        offline_alert: Duration::ZERO,
        maintenance_dir: Some(root.join("maintenance")),
        adb: ictl_android::adb::Adb::new(closed_port()),
    }
}

/// A daemon controlling the emulator [`EMULATOR`] (a Google one), its agent's surface `fake` when there is one. No
/// supervision round ever runs
pub(crate) struct Rig {
    _tmp: tempfile::TempDir,
    pub(crate) d: Arc<Daemon>,
}

pub(crate) async fn rig_with(fake: Option<FakeDevice>, state: DeviceState) -> Rig {
    let tmp = tempfile::tempdir().unwrap();
    let d = Daemon::new(config(tmp.path()));
    {
        let mut g = d.inner.lock().await;
        let id = DeviceId::parse(EMULATOR).unwrap();
        let props: BTreeMap<String, String> = [
            ("ro.boot.qemu.avd_name", "Pixel_9a"),
            ("ro.product.manufacturer", "Google"),
            ("ro.product.model", "sdk_gphone64_arm64"),
            ("ro.build.version.release", "16"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect();
        let info = devices::device_info(&id, &props);
        let current = Current { id, serial: "emulator-5554".into(), transport_id: Some(1), info, props };
        if let Some(fake) = fake {
            g.agent.install(Conn::of(&current), Dev::Fake(Box::new(fake)));
        }
        g.current = Some(current);
        g.state = state;
        d.publish(&g);
    }
    Rig { _tmp: tmp, d }
}

pub(crate) async fn rig(fake: FakeDevice) -> Rig {
    rig_with(Some(fake), DeviceState::Ready).await
}

pub(crate) fn device() -> FakeDevice {
    FakeDevice::new(SCREEN)
}

impl Rig {
    pub(crate) async fn call(&self, req: Request, ctx: CallCtx) -> Response {
        self.call_queued(req, Instant::now(), ctx).await
    }

    async fn call_queued(&self, req: Request, queued_at: Instant, ctx: CallCtx) -> Response {
        let handling = ictl_l10n::scope(ictl_l10n::Lang::En, self.d.handle(req, queued_at, ctx));
        tokio::time::timeout(WAIT, handling).await.expect("answered")
    }

    /// What the device was sent, without the reads of the screen's state ([`SCREEN_STATE`]) that every look at the
    /// lock screen makes
    pub(crate) async fn ops(&self) -> Vec<String> {
        self.all_ops().await.into_iter().filter(|o| o != SCREEN_STATE).collect()
    }

    /// Every operation of the device, the reads of the screen's state included
    pub(crate) async fn all_ops(&self) -> Vec<String> {
        self.d.inner.lock().await.surface().expect("a device").fake().ops()
    }

    async fn open(&self, apps: &[&str]) -> (Arc<Task>, String) {
        let apps: Vec<String> = apps.iter().map(|a| a.to_string()).collect();
        let (task, opened) = self.d.open_task("Check the settings", "test", &apps, None).await.unwrap();
        (task, opened.token)
    }
}

fn tap() -> Request {
    Request::Tap { x: 10.0, y: 20.0, count: 1 }
}

fn with_token(token: &str) -> CallCtx {
    CallCtx { task: Some(token.to_owned()), ..CallCtx::default() }
}

/// The error's text and failure
pub(crate) fn error(r: Response) -> (String, Option<ActionFailure>) {
    match r {
        Response::Error { message, failure, .. } => (message, failure),
        other => panic!("not an error: {other:?}"),
    }
}

pub(crate) fn text(r: Response) -> String {
    match r {
        Response::Text { text, .. } => text,
        other => panic!("not a text: {other:?}"),
    }
}

/// The task's events so far, as `event: data` lines
async fn events(task: &Task) -> Vec<String> {
    task.subscribe().await.events.iter().map(|(_, e)| format!("{}: {}", e.event, e.data)).collect()
}

#[tokio::test]
async fn untasked_tap_is_refused_while_a_task_runs() {
    let r = rig(device()).await;
    r.open(&[]).await;
    let (message, failure) = error(r.call(tap(), CallCtx::default()).await);
    assert!(message.starts_with("AI task “Check the settings” is operating this device"), "{message}");
    assert_eq!(failure, PREFLIGHT);
    assert!(r.ops().await.is_empty(), "nothing reached the device");
}

#[tokio::test]
async fn task_tap_is_admitted_and_stepped() {
    let r = rig(device()).await;
    let (task, token) = r.open(&[]).await;
    let resp = r.call(tap(), with_token(&token)).await;
    match &resp {
        Response::Text { device, .. } => assert_eq!(device.as_ref().map(|d| d.udid.as_str()), Some(EMULATOR)),
        other => panic!("{other:?}"),
    }
    assert_eq!(text(resp), "Tapped (10,20)");
    assert_eq!(r.ops().await, ["tap_count(10,20, 1)"]);
    // a step of its own, begun and done
    let steps: Vec<String> = events(&task).await.into_iter().filter(|e| e.starts_with("step: ")).collect();
    assert_eq!(steps.len(), 2, "{steps:?}");
    assert!(steps[0].contains(r#""status":"running""#) && steps[0].contains(r#""tool":"tap""#), "{}", steps[0]);
    assert!(steps[1].contains(r#""status":"ok""#) && steps[1].contains("Tapped (10,20)"), "{}", steps[1]);
}

#[tokio::test]
async fn a_tap_of_several_is_said_so() {
    let r = rig(device()).await;
    let resp = r.call(Request::Tap { x: 10.5, y: 20.0, count: 2 }, CallCtx::default()).await;
    assert_eq!(text(resp), "Tapped (10.5,20), 2 times");
    assert_eq!(r.ops().await, ["tap_count(10.5,20, 2)"]);
}

#[tokio::test]
async fn expect_udid_mismatch_is_refused() {
    let r = rig(device()).await;
    let ctx = CallCtx { expect_udid: Some("emulator:Other".into()), ..CallCtx::default() };
    let (message, failure) = error(r.call(tap(), ctx).await);
    assert_eq!(
        message,
        "The controlled device changed (it was emulator:Other, now it is emulator:Pixel_9a); not carried out. \
         Check with iphone_list_devices first"
    );
    assert_eq!(failure, PREFLIGHT);
    assert!(r.ops().await.is_empty());
}

#[tokio::test]
async fn stale_queued_action_is_dropped() {
    let r = rig(device()).await;
    let queued_at = Instant::now() - Duration::from_secs(31);
    let (message, failure) = error(r.call_queued(tap(), queued_at, CallCtx::default()).await);
    assert_eq!(
        message,
        "The daemon is busy and this action waited in the queue for more than 30 seconds, so it was dropped (it \
         could have landed on a changed screen); take a screenshot and try again"
    );
    assert_eq!(failure, PREFLIGHT);
    assert!(r.ops().await.is_empty());
    // a look isn't dropped for waiting: it lands nowhere
    assert!(matches!(r.call_queued(Request::Status, queued_at, CallCtx::default()).await, Response::Text { .. }));
}

#[tokio::test]
async fn ios_only_request_says_not_on_android() {
    let r = rig(device()).await;
    let (message, failure) = error(r.call(Request::Resign { force: true }, CallCtx::default()).await);
    assert_eq!(message, "Not available on Android (resign)");
    assert_eq!(failure, PREFLIGHT);
    for req in [Request::Doctor, Request::WifiList, Request::ScreenStream, Request::UnlockReset] {
        let (message, failure) = error(r.call(req, CallCtx::default()).await);
        assert!(message.starts_with("Not available on Android ("), "{message}");
        assert_eq!(failure, PREFLIGHT);
    }
}

#[tokio::test]
async fn bad_button_is_preflight() {
    let r = rig(device()).await;
    let (message, failure) = error(r.call(Request::PressButton { button: "menu".into() }, CallCtx::default()).await);
    assert_eq!(message, "button must be home / back / recents / volume_up / volume_down / lock");
    assert_eq!(failure, PREFLIGHT);
    assert!(r.ops().await.is_empty());
}

#[test]
fn android_buttons_are_its_keys() {
    use ictl_android::ops;
    let names = ["home", "back", "recents", "lock", "volume_up", "volume-up", "volume_down", "volume-down"];
    let keys: Vec<Option<u32>> = names.iter().map(|b| super::button_keycode(b)).collect();
    let want = [
        ops::HOME,
        ops::BACK,
        ops::APP_SWITCH,
        ops::POWER,
        ops::VOLUME_UP,
        ops::VOLUME_UP,
        ops::VOLUME_DOWN,
        ops::VOLUME_DOWN,
    ];
    assert_eq!(keys, want.map(Some));
    assert_eq!(super::button_keycode("Home"), None);
}

#[test]
fn the_limits_are_the_ios_daemons() {
    let en = |req: Request| ictl_l10n::with_lang(ictl_l10n::Lang::En, || super::check_request(&req));
    assert_eq!(en(Request::Tap { x: 1.0, y: 1.0, count: 11 }), Err("count must be a whole number from 1 to 10".into()));
    assert_eq!(en(Request::Tap { x: f64::NAN, y: 1.0, count: 1 }), Err("x and y must be valid numbers".into()));
    assert_eq!(en(Request::Settle { max_ms: 30_001 }), Err("max_ms can't exceed 30000".into()));
    assert_eq!(
        en(Request::LongPress { x: 1.0, y: 1.0, seconds: 11.0 }),
        Err("seconds must be between 0 and 10".into())
    );
    assert_eq!(
        en(Request::Swipe { from: (1.0, 1.0), to: (2.0, 2.0), seconds: 6.0, hold: 5.0 }),
        Err("seconds plus hold must be at most 10 s".into())
    );
    assert_eq!(en(Request::PressButton { button: "recents".into() }), Ok(()));
}

#[tokio::test]
async fn launcher_is_in_task_scope() {
    // in front: the launcher, when the action is looked at and again once it holds the device
    let r = rig(device().with_surface(|s| s.with_foregrounds([Some(LAUNCHER), Some(LAUNCHER)]))).await;
    let (task, token) = r.open(&["com.example"]).await;
    let opened = events(&task).await.remove(0);
    let apps = format!(r#""apps":["com.example","{LAUNCHER}","com.android.launcher3","com.android.systemui"]"#);
    assert!(opened.contains(&apps), "{opened}");
    assert_eq!(text(r.call(tap(), with_token(&token)).await), "Tapped (10,20)");
    assert_eq!(r.ops().await, ["tap_count(10,20, 1)"]);
    assert!(!events(&task).await.iter().any(|e| e.starts_with("confirm: ")), "nobody was asked");
}

#[tokio::test]
async fn a_task_without_apps_has_no_scope() {
    let r = rig(device().with_surface(|s| s.with_foregrounds([Some("com.other")]))).await;
    let (task, token) = r.open(&[]).await;
    assert!(!task.scoped());
    assert_eq!(text(r.call(tap(), with_token(&token)).await), "Tapped (10,20)");
}

/// Review focus 4: an action in an app outside the task's scope waits for the user; a no sends nothing
#[tokio::test]
async fn out_of_scope_tap_asks_and_a_no_sends_nothing() {
    let r = rig(device().with_surface(|s| s.with_foregrounds([Some("com.other")]))).await;
    let (task, token) = r.open(&["com.example"]).await;
    let d = r.d.clone();
    let tapping = tokio::spawn(async move {
        ictl_l10n::scope(ictl_l10n::Lang::En, d.handle(tap(), Instant::now(), with_token(&token))).await
    });
    let deadline = Instant::now() + WAIT;
    while !events(&task).await.iter().any(|e| e.starts_with("confirm: ")) {
        assert!(Instant::now() < deadline, "the user wasn't asked");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(r.ops().await.is_empty(), "nothing sent while the user decides");
    let no = Request::TaskControl {
        id: task.id().to_owned(),
        action: "confirm".into(),
        step: None,
        approve: false,
        by: Some("test".into()),
        for_pid: None,
        text: None,
    };
    assert_eq!(text(r.call(no, CallCtx::default()).await), "ok");
    let (message, failure) = error(tokio::time::timeout(WAIT, tapping).await.unwrap().unwrap());
    assert!(message.starts_with("The user didn't allow going outside the task's scope"), "{message}");
    assert_eq!(failure, PREFLIGHT);
    assert!(r.ops().await.is_empty());
}

#[tokio::test]
async fn task_apps_are_resolved_on_the_device() {
    let installed = stdout("package:com.example.notes\npackage:com.android.chrome\n");
    let r = rig(device().with_shell("pm list packages", installed)).await;
    let (task, _) = r.open(&["notes"]).await;
    let opened = events(&task).await.remove(0);
    assert!(opened.contains(r#""apps":["com.example.notes","#), "{opened}");
    task.abandon();
    // a name no package holds: no task
    let apps = vec!["telegram".to_owned()];
    let refused =
        ictl_l10n::scope(ictl_l10n::Lang::En, r.d.open_task("t", "o", &apps, None)).await.map(|_| ()).unwrap_err();
    assert_eq!(refused, "No app named \"telegram\"; see iphone_list_apps");
}

#[tokio::test]
async fn an_agent_not_ready_sends_nothing() {
    let r = rig_with(None, DeviceState::WdaStarting { last_error: None }).await;
    let (message, failure) = error(r.call(tap(), CallCtx::default()).await);
    assert_eq!(
        message,
        "The UiAutomator2 agent is unavailable (Starting the UiAutomator2 agent); nothing was done. The daemon starts \
         it by itself, try again shortly"
    );
    assert_eq!(failure, PREFLIGHT);
}

#[tokio::test]
async fn another_endpoint_is_refused() {
    let r = rig(device()).await;
    let ctx = CallCtx { expect_endpoint: Some("elsewhere:0".into()), ..CallCtx::default() };
    let (message, failure) = error(r.call(tap(), ctx).await);
    assert_eq!(message, "The connection changed; observe the screen again");
    assert_eq!(failure, PREFLIGHT);
    assert!(r.ops().await.is_empty());
    // the one published is this connection
    let endpoint = r.d.snapshot().endpoint_id.expect("published");
    let ctx = CallCtx { expect_endpoint: Some(endpoint), ..CallCtx::default() };
    assert_eq!(text(r.call(tap(), ctx).await), "Tapped (10,20)");
    assert_eq!(r.ops().await, ["tap_count(10,20, 1)"]);
}

#[tokio::test]
async fn a_caller_gone_while_queued_sends_nothing() {
    let r = rig(device()).await;
    let held = r.d.inner.lock().await;
    let (tx, rx) = tokio::sync::oneshot::channel();
    let d = r.d.clone();
    let tapping = tokio::spawn(async move {
        let ctx = CallCtx { gone: Some(rx), ..CallCtx::default() };
        ictl_l10n::scope(ictl_l10n::Lang::En, d.handle(tap(), Instant::now(), ctx)).await
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    tx.send(()).unwrap();
    let (message, failure) = error(tokio::time::timeout(WAIT, tapping).await.unwrap().unwrap());
    assert_eq!(message, "The caller cancelled; the request was not carried out");
    assert_eq!(failure, PREFLIGHT);
    drop(held);
    assert!(r.ops().await.is_empty());
}

#[tokio::test]
async fn a_background_check_gives_way() {
    let r = rig(device()).await;
    let held = r.d.inner.lock().await;
    let ctx = CallCtx { background: true, ..CallCtx::default() };
    match r.call(Request::Status, ctx).await {
        Response::Text { data, .. } => assert_eq!(data, Some(Data::Busy)),
        other => panic!("{other:?}"),
    }
    drop(held);
}

#[tokio::test]
async fn an_action_drops_what_was_read_but_a_tap_by_name_that_keeps_the_layout() {
    let r = rig(device()).await;
    {
        let mut g = r.d.inner.lock().await;
        g.cache.elements = Some((Instant::now(), Tree::default()));
        g.cache.swiped_tree = Some(Swiped::now(Tree::default(), true));
        g.cache.seen.saw_tree(&Tree::default());
    }
    r.call(tap(), CallCtx::default()).await;
    {
        let mut g = r.d.inner.lock().await;
        assert!(g.cache.elements.is_none() && g.cache.swiped_tree.is_none());
        assert!(g.cache.before_action.is_some(), "the screen read before the tap is the one before it");
        assert!(g.cache.seen.tree.is_none(), "nothing seen since");
        g.cache.elements = Some((Instant::now(), Tree::default()));
    }
    let keeps = Request::TapElement {
        text: "OK".into(),
        index: 0,
        max_age_ms: 1000,
        scroll: None,
        selector: Default::default(),
    };
    r.call(keeps, CallCtx::default()).await;
    assert!(r.d.inner.lock().await.cache.elements.is_some(), "kept for a tap by name with max_age_ms");
}

#[tokio::test]
async fn task_streams_are_not_answered_here() {
    let r = rig(device()).await;
    let (message, _) = error(r.call(Request::TaskEvents { id: "x".into() }, CallCtx::default()).await);
    assert_eq!(message, "task_open and task_events are streaming requests: open them with open_task / task_events");
}

/// A text field that holds `text`
fn holding(text: &str) -> Option<ictl_android::ops::FocusedField> {
    Some(ictl_android::ops::FocusedField {
        id: "f1".into(),
        kind: "TextField".into(),
        text: text.into(),
        password: false,
    })
}

/// The task's steps begun, as their events' data
async fn begun(task: &Task) -> Vec<String> {
    events(task).await.into_iter().filter(|e| e.starts_with("step: ") && e.contains(r#""status":"running""#)).collect()
}

/// A typed text is the user's (a password, a code): a step of its own doesn't keep it in the task's log
#[tokio::test]
async fn auto_step_does_not_log_typed_text() {
    let r = rig(device().with_focused([holding(""), holding("s3cret")])).await;
    let (task, token) = r.open(&[]).await;
    let req = Request::TypeText { text: "s3cret".into(), submit: false };
    assert_eq!(text(r.call(req, with_token(&token)).await), "Typed 6 characters");
    assert_eq!(r.ops().await, [r#"set_text(f1, "s3cret", false)"#], "typed as it is");
    let all = events(&task).await;
    assert!(!all.iter().any(|e| e.contains("s3cret")), "{all:?}");
    let steps = begun(&task).await;
    assert_eq!(steps.len(), 1, "{steps:?}");
    assert!(steps[0].contains(r#""text":"••••••""#) && steps[0].contains(r#""submit":false"#), "{}", steps[0]);
}

#[tokio::test(start_paused = true)]
async fn replace_text_is_masked_too() {
    let r = rig(device().with_focused([holding("old"), holding("s3cret")])).await;
    let (task, token) = r.open(&[]).await;
    let req = Request::ReplaceText { text: "s3cret".into(), submit: true };
    assert_eq!(text(r.call(req, with_token(&token)).await), "Replaced the field with 6 characters and pressed Return");
    let all = events(&task).await;
    assert!(!all.iter().any(|e| e.contains("s3cret")), "{all:?}");
    let steps = begun(&task).await;
    assert_eq!(steps.len(), 1, "{steps:?}");
    assert!(steps[0].contains(r#""text":"••••••""#) && steps[0].contains(r#""submit":true"#), "{}", steps[0]);
}

/// A step the MCP server announced is its own (it hides a secret step's text there, #400): the daemon neither adds
/// one nor changes it
#[tokio::test]
async fn announced_steps_are_unaffected() {
    let r = rig(device().with_focused([holding(""), holding("hello")])).await;
    let (task, token) = r.open(&[]).await;
    let args = serde_json::json!({"text": "hello", "submit": false});
    let announce = Request::TaskStep { tool: "iphone_type_text".into(), args: args.clone(), steer: false };
    let step: u64 = text(r.call(announce, with_token(&token)).await).trim().parse().expect("a step number");
    let ctx = CallCtx { task_step: Some(step), ..with_token(&token) };
    let req = Request::TypeText { text: "hello".into(), submit: false };
    assert_eq!(text(r.call(req, ctx).await), "Typed 5 characters");
    let steps = begun(&task).await;
    assert_eq!(steps.len(), 1, "no step of its own: {steps:?}");
    assert!(steps[0].contains(&format!(r#""args":{args}"#)), "as announced: {}", steps[0]);
}

/// Review 2: the answer to a step of its own can quote the text typed (a field that reads otherwise): the task's log
/// hides it, the caller's answer keeps it
#[tokio::test(start_paused = true)]
async fn a_mismatch_on_an_auto_step_keeps_typed_text_out_of_the_log() {
    let r = rig(device().with_focused([holding(""), holding("hel")])).await;
    let (task, token) = r.open(&[]).await;
    let req = Request::TypeText { text: "hello\nworld".into(), submit: false };
    let (message, _) = error(r.call(req, with_token(&token)).await);
    assert!(message.contains("“hello”"), "the caller's answer quotes it: {message}");
    let all = events(&task).await;
    assert!(!all.iter().any(|e| e.contains("hello") || e.contains("world")), "{all:?}");
    assert!(all.iter().any(|e| e.contains("“••••••”")), "{all:?}");
}
