//! The request pipeline against a scripted device ([`FakeDevice`]) and tasks kept in memory: no adb server, no device

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ictl_android::fake::{FakeDevice, stdout};
use ictl_android::identity::DeviceId;
use ictl_android::ops::ShellOutput;
use ictl_behavior::fake::{Method, tree_of};
use ictl_behavior::{Failure, Swiped};
use ictl_protocol::{ActionFailure, Data, Delivery, DeviceState, FailureStage, Request, Response, instance};
use ictl_tasks::{Target, Task};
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

pub(crate) fn config(root: &Path) -> Config {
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
        agent_source: crate::config::ApkSource::DataDir,
        offline_alert: Duration::ZERO,
        wifi_handoff: Duration::ZERO,
        notify: ictl_notify::NotifyConfig::default(),
        maintenance_dir: Some(root.join("maintenance")),
        adb: ictl_android::adb::Adb::new(closed_port()),
    }
}

/// A Slack webhook on a local port nothing listens on: a channel set up, whose sends fail at once. reqwest has no TLS
/// provider of its own (`rustls-no-provider`): the program installs one at startup, this for the tests
pub(crate) fn closed_slack() -> String {
    // rustls 0.23.48+ deprecated ring::default_provider (no PQ support); intentionally kept per Cargo.toml.
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    format!("http://{}/services/T000/B000/XXXX", closed_port())
}

/// A daemon controlling the emulator [`EMULATOR`] (a Google one), its agent's surface `fake` when there is one. No
/// supervision round ever runs
pub(crate) struct Rig {
    _tmp: tempfile::TempDir,
    pub(crate) d: Arc<Daemon>,
}

pub(crate) async fn rig_with(fake: Option<FakeDevice>, state: DeviceState) -> Rig {
    rig_on(None, fake, state).await
}

/// [`rig_with`], its adb server `adb` when given (a closed port otherwise)
pub(crate) async fn rig_on(adb: Option<ictl_android::adb::Adb>, fake: Option<FakeDevice>, state: DeviceState) -> Rig {
    let tmp = tempfile::tempdir().unwrap();
    let mut cfg = config(tmp.path());
    if let Some(adb) = adb {
        cfg.adb = adb;
    }
    let d = Daemon::new(cfg);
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
        let current = Current { id, serial: "emulator-5554".into(), transport_id: Some(1), read: None, info, props };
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
    let touch = Request::Touch { phase: ictl_protocol::TouchPhase::Down, x: 1.0, y: 2.0 };
    let keys = Request::Keys { keys: vec![ictl_protocol::KeyChord { key: 0x04, modifiers: vec![] }] };
    for req in [Request::ScreenStream, Request::WebTargets, touch, keys] {
        let (message, failure) = error(r.call(req, CallCtx::default()).await);
        assert!(message.starts_with("Not available on Android ("), "{message}");
        assert_eq!(failure, PREFLIGHT);
    }
    // the agent's picture is: the connection serves it before any request is handled (`crate::mjpeg`)
    let (message, _) = error(r.call(Request::MjpegStream, CallCtx::default()).await);
    assert_eq!(message, "This request isn't answered here");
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

const CHROME: &str = "com.android.chrome";
const PERMISSIONS: &str = "com.google.android.permissioncontroller";
const URL: &str = "https://example.com/a";
/// What finds the app that opens a link ([`crate::tools::apps::url_handler`])
const URL_HANDLER: &str = "cmd package resolve-activity --brief -a android.intent.action.VIEW";

fn open_url() -> Request {
    Request::OpenUrl { url: URL.into() }
}

/// What `cmd package resolve-activity --brief` prints when it finds `component`
fn resolved(component: &str) -> ShellOutput {
    stdout(&format!("priority=0 preferredOrder=0 match=0x208000 specificIndex=-1 isDefault=true\n{component}\n"))
}

/// The screen of the app that opened a link, drawn: the link is answered at once
fn drawn() -> Tree {
    tree_of(SCREEN, &[("Button", "Search", (0.0, 100.0, 400.0, 60.0))])
}

/// A system dialog: a permission prompt
fn permission_prompt() -> Tree {
    tree_of(SCREEN, &[("Alert", "Allow Example to send notifications?", (20.0, 300.0, 360.0, 200.0))])
}

/// `req` sent for the task, until the user is asked: the request on its way and the question (`confirm: ` event)
async fn asked(r: &Rig, task: &Task, token: &str, req: Request) -> (tokio::task::JoinHandle<Response>, String) {
    let d = r.d.clone();
    let ctx = with_token(token);
    let sending =
        tokio::spawn(async move { ictl_l10n::scope(ictl_l10n::Lang::En, d.handle(req, Instant::now(), ctx)).await });
    let deadline = Instant::now() + WAIT;
    loop {
        if let Some(q) = events(task).await.into_iter().find(|e| e.starts_with("confirm: ")) {
            return (sending, q);
        }
        assert!(Instant::now() < deadline, "the user wasn't asked");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// The user's answer to the task's question, then the answer of the request that waited for it
async fn answer(r: &Rig, task: &Task, approve: bool, sending: tokio::task::JoinHandle<Response>) -> Response {
    let control = Request::TaskControl {
        id: task.id().to_owned(),
        action: "confirm".into(),
        step: None,
        approve,
        by: Some("test".into()),
        for_pid: None,
        text: None,
    };
    assert_eq!(text(r.call(control, CallCtx::default()).await), "ok");
    tokio::time::timeout(WAIT, sending).await.unwrap().unwrap()
}

fn asked_nothing(all: &[String]) -> bool {
    !all.iter().any(|e| e.starts_with("confirm: "))
}

/// R16: a link in a scoped task is about the app that opens it on this phone, never Safari
#[tokio::test]
async fn url_in_a_scoped_task_asks_about_the_app_that_opens_it() {
    let r =
        rig(device().with_shell(URL_HANDLER, resolved("com.android.chrome/com.google.android.apps.chrome.Main"))).await;
    let (task, token) = r.open(&["com.example"]).await;
    let (sending, question) = asked(&r, &task, &token, open_url()).await;
    assert!(question.contains("Open an app outside the task's scope: com.android.chrome"), "{question}");
    assert!(!question.contains("Safari"), "{question}");
    let (message, failure) = error(answer(&r, &task, false, sending).await);
    assert!(message.starts_with("The user didn't allow going outside the task's scope"), "{message}");
    assert_eq!(failure, PREFLIGHT);
    assert_eq!(r.ops().await, [format!("shell({URL_HANDLER} -d '{URL}')")], "only looked up, nothing opened");
}

#[tokio::test]
async fn url_opened_by_an_app_in_scope_is_not_asked() {
    let d = device()
        .with_shell(URL_HANDLER, resolved("com.android.chrome/com.google.android.apps.chrome.Main"))
        .with_surface(|s| s.with_foregrounds([Some(LAUNCHER), Some(CHROME)]).with_trees([drawn()]));
    let r = rig(d).await;
    let (task, token) = r.open(&[CHROME]).await;
    let opened = text(r.call(open_url(), with_token(&token)).await);
    assert_eq!(opened, format!("Opened {URL} (foreground {CHROME})"));
    assert!(asked_nothing(&events(&task).await));
}

/// No app found for the link, or the system's chooser (several could): which app opens it isn't known, asked every
/// time, and the scope stays as it is
#[tokio::test]
async fn url_with_no_handler_or_a_chooser_always_asks_in_a_scoped_task() {
    for found in [resolved("android/com.android.internal.app.ResolverActivity"), stdout("No activity found\n")] {
        let r = rig(device().with_shell(URL_HANDLER, found)).await;
        let (task, token) = r.open(&["com.example"]).await;
        let (sending, question) = asked(&r, &task, &token, open_url()).await;
        assert!(question.contains(r#""action":"Open a link""#), "{question}");
        assert!(question.contains(URL) && question.contains("Which app opens it isn't known"), "{question}");
        assert!(!question.contains("Safari"), "{question}");
        let (message, failure) = error(answer(&r, &task, false, sending).await);
        assert!(message.starts_with("The user didn't allow this action (Open a link)"), "{message}");
        assert_eq!(failure, PREFLIGHT);
        assert!(!task.within_scope(&Target::Launch("android".into())));
    }
}

#[tokio::test]
async fn approving_a_url_adds_the_handler_not_safari() {
    let d = device()
        .with_shell(URL_HANDLER, resolved("com.android.chrome/com.google.android.apps.chrome.Main"))
        .with_surface(|s| s.with_foregrounds([Some(LAUNCHER), Some(CHROME)]).with_trees([drawn()]));
    let r = rig(d).await;
    let (task, token) = r.open(&["com.example"]).await;
    let (sending, _) = asked(&r, &task, &token, open_url()).await;
    assert_eq!(text(answer(&r, &task, true, sending).await), format!("Opened {URL} (foreground {CHROME})"));
    assert!(task.within_scope(&Target::Foreground(CHROME.into())), "the handler joined the scope");
    let safari = Target::Foreground("com.apple.mobilesafari".into());
    assert!(!task.within_scope(&safari), "Safari is no app of this phone");
}

#[tokio::test]
async fn url_in_an_unscoped_task_is_not_asked() {
    let r =
        rig(device().with_surface(|s| s.with_foregrounds([Some(LAUNCHER), Some(CHROME)]).with_trees([drawn()]))).await;
    let (task, token) = r.open(&[]).await;
    let opened = text(r.call(open_url(), with_token(&token)).await);
    assert_eq!(opened, format!("Opened {URL} (foreground {CHROME})"));
    assert!(asked_nothing(&events(&task).await));
    assert!(!r.ops().await.iter().any(|o| o.starts_with(&format!("shell({URL_HANDLER}"))), "not looked up");
}

/// As iOS, where SpringBoard's alerts are in every scope: a system dialog in front (a dialog package's window
/// showing an `Alert`) is the system's, not an app out of scope
#[tokio::test]
async fn permission_dialog_in_front_is_in_scope_of_a_scoped_task() {
    let d = device().with_surface(|s| s.with_foregrounds([Some(PERMISSIONS)]).with_trees([permission_prompt()]));
    let r = rig(d).await;
    let (task, token) = r.open(&["com.example"]).await;
    let tapped = text(r.call(tap(), with_token(&token)).await);
    assert!(tapped.starts_with("Tapped (10,20)"), "{tapped}");
    assert_eq!(r.ops().await, ["tap_count(10,20, 1)"]);
    assert!(asked_nothing(&events(&task).await));
}

/// Settings › Permissions is the permission controller's page, no dialog: an app out of scope, asked about
#[tokio::test]
async fn permissions_settings_page_is_still_out_of_scope() {
    let page = tree_of(SCREEN, &[("Button", "Allow only while using the app", (0.0, 200.0, 400.0, 60.0))]);
    let r = rig(device().with_surface(|s| s.with_foregrounds([Some(PERMISSIONS)]).with_trees([page]))).await;
    let (task, token) = r.open(&["com.example"]).await;
    let (sending, question) = asked(&r, &task, &token, tap()).await;
    assert!(question.contains(&format!("Act in an app outside the task's scope: {PERMISSIONS}")), "{question}");
    error(answer(&r, &task, false, sending).await);
    assert!(r.ops().await.is_empty());
}

/// A dialog package in front whose tree can't be read: it may be the page, so it is asked about as any app
#[tokio::test]
async fn dialog_tree_unreadable_asks_as_before() {
    let d = device().with_surface(|s| {
        s.with_foregrounds([Some(PERMISSIONS)]).with_trees([permission_prompt()]).fail_on(
            Method::Tree,
            1,
            Failure::msg("no tree"),
        )
    });
    let r = rig(d).await;
    let (task, token) = r.open(&["com.example"]).await;
    let (sending, question) = asked(&r, &task, &token, tap()).await;
    assert!(question.contains(&format!("Act in an app outside the task's scope: {PERMISSIONS}")), "{question}");
    error(answer(&r, &task, false, sending).await);
    assert!(r.ops().await.is_empty());
}

/// The app's own screen when the action is looked at, its permission prompt once the action holds the device
#[tokio::test]
async fn recheck_accepts_a_permission_dialog_that_appeared_after_the_gate() {
    let d = device().with_surface(|s| {
        s.with_foregrounds([Some("com.example"), Some(PERMISSIONS)]).with_trees([permission_prompt()])
    });
    let r = rig(d).await;
    let (task, token) = r.open(&["com.example"]).await;
    let tapped = text(r.call(tap(), with_token(&token)).await);
    assert!(tapped.starts_with("Tapped (10,20)"), "{tapped}");
    assert_eq!(r.ops().await, ["tap_count(10,20, 1)"]);
    assert!(asked_nothing(&events(&task).await));
}

/// Fix round 1: "Open a link" approved for a link no app is known to open: it is opened, and nothing joins the scope
#[tokio::test]
async fn approving_a_link_whose_app_is_unknown_opens_it_and_adds_nothing() {
    let d = device()
        .with_shell(URL_HANDLER, stdout("No activity found\n"))
        .with_surface(|s| s.with_foregrounds([Some(LAUNCHER), Some(CHROME)]).with_trees([drawn()]));
    let r = rig(d).await;
    let (task, token) = r.open(&["com.example"]).await;
    let (sending, question) = asked(&r, &task, &token, open_url()).await;
    assert!(question.contains(r#""action":"Open a link""#), "{question}");
    assert_eq!(text(answer(&r, &task, true, sending).await), format!("Opened {URL} (foreground {CHROME})"));
    assert!(r.ops().await.contains(&format!("shell(am start -a android.intent.action.VIEW -d '{URL}')")));
    let opened = events(&task).await.remove(0);
    let apps = format!(r#""apps":["com.example","{LAUNCHER}","com.android.launcher3","com.android.systemui"]"#);
    assert!(opened.contains(&apps), "{opened}");
    assert!(!task.within_scope(&Target::Foreground(CHROME.into())), "nothing joined the scope");
    assert!(!task.within_scope(&Target::Foreground("android".into())));
}

/// Fix round 1: the phone can't be asked which app opens the link (the command didn't run): said so, nobody asked
#[tokio::test]
async fn a_link_whose_look_up_fails_is_refused_not_asked() {
    let r = rig(device().fail_op("shell", Failure::msg("device offline"))).await;
    let (task, token) = r.open(&["com.example"]).await;
    let (message, failure) = error(r.call(open_url(), with_token(&token)).await);
    assert!(message.contains("device offline"), "{message}");
    assert_eq!(failure, PREFLIGHT);
    assert!(asked_nothing(&events(&task).await));
    assert_eq!(r.ops().await, [format!("shell({URL_HANDLER} -d '{URL}')")], "nothing opened");
}

fn reset_device(udid: Option<&str>) -> Request {
    Request::UnlockResetDevice { udid: udid.map(str::to_owned) }
}

fn flag(r: &Rig, id: &str) -> ictl_unlock::DeviceFlag {
    crate::secrets::Secrets::new(&r.d.cfg.root).flag(&DeviceId::parse(id).unwrap())
}

#[tokio::test]
async fn unlock_reset_clears_the_record_of_the_current_device() {
    let r = rig(device()).await;
    flag(&r, EMULATOR).disable("t").unwrap();
    assert!(flag(&r, EMULATOR).is_disabled());
    r.d.inner.lock().await.unlock.passcode_at = Some(Instant::now());
    // the request of an older client, and the one that names no device, both mean the device controlled
    let said = text(r.call(Request::UnlockReset, CallCtx::default()).await);
    assert!(said.starts_with("Auto-unlock re-enabled for Pixel_9a"), "{said}");
    assert!(!flag(&r, EMULATOR).is_disabled());
    assert!(r.d.inner.lock().await.unlock.passcode_at.is_none(), "the lock screen is looked at again");
    let said = text(r.call(reset_device(None), CallCtx::default()).await);
    assert!(said.starts_with("Auto-unlock wasn't disabled for Pixel_9a"), "{said}");
}

#[tokio::test]
async fn unlock_reset_with_device_names_any_id() {
    let r = rig(device()).await;
    flag(&r, "emulator:ictl-ci").disable("t").unwrap();
    flag(&r, EMULATOR).disable("t").unwrap();
    // not connected, and another than the one controlled; the id is trimmed
    let said = text(r.call(reset_device(Some(" emulator:ictl-ci ")), CallCtx::default()).await);
    assert_eq!(said, "Auto-unlock re-enabled for emulator:ictl-ci");
    assert!(!flag(&r, "emulator:ictl-ci").is_disabled());
    assert!(flag(&r, EMULATOR).is_disabled(), "the device controlled keeps its record");
    let said = text(r.call(reset_device(Some("emulator:ictl-ci")), CallCtx::default()).await);
    assert_eq!(said, "Auto-unlock wasn't disabled for emulator:ictl-ci");
}

#[tokio::test]
async fn unlock_reset_without_device_and_none_controlled_is_refused() {
    let r = rig(device()).await;
    r.d.inner.lock().await.current = None;
    let (message, _) = error(r.call(reset_device(None), CallCtx::default()).await);
    assert_eq!(message, "no device controlled; pass --device");
    let (message, _) = error(r.call(reset_device(Some("  ")), CallCtx::default()).await);
    assert_eq!(message, "no device controlled; pass --device");
}

#[tokio::test]
async fn unlock_reset_while_the_device_is_busy_is_not_sent() {
    let r = rig(device()).await;
    flag(&r, EMULATOR).disable("t").unwrap();
    let held = r.d.inner.lock().await;
    let (message, failure) = error(r.call(Request::UnlockReset, CallCtx::default()).await);
    drop(held);
    assert!(
        message.contains("may be entering the passcode") && message.contains("run unlock-reset again"),
        "{message}"
    );
    assert_eq!(failure, PREFLIGHT);
    assert!(flag(&r, EMULATOR).is_disabled(), "nothing was changed");
}

#[tokio::test]
async fn an_ai_task_cannot_re_enable_auto_unlock() {
    let r = rig(device()).await;
    let (_task, token) = r.open(&[]).await;
    flag(&r, EMULATOR).disable("t").unwrap();
    let (message, failure) = error(r.call(Request::UnlockReset, with_token(&token)).await);
    assert!(message.starts_with("An AI task can't re-enable auto-unlock"), "{message}");
    assert_eq!(failure, PREFLIGHT);
    assert!(flag(&r, EMULATOR).is_disabled());
}

#[tokio::test]
async fn snapshot_reports_passcode_and_disabled() {
    let r = rig(device()).await;
    let secrets = crate::secrets::Secrets::new(&r.d.cfg.root);
    let id = DeviceId::parse(EMULATOR).unwrap();
    let s = r.d.snapshot();
    assert!(!s.auto_unlock && !s.unlock_disabled);
    let file = secrets.passcode_file(&id);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, "12a4").unwrap();
    assert!(!r.d.snapshot().auto_unlock, "not a PIN");
    std::fs::write(&file, "1234\n").unwrap();
    assert!(r.d.snapshot().auto_unlock);
    flag(&r, EMULATOR).disable("t").unwrap();
    let s = r.d.snapshot();
    assert!(s.auto_unlock && s.unlock_disabled);
    // no device controlled: nothing is saved or disabled for it
    r.d.inner.lock().await.current = None;
    {
        let g = r.d.inner.lock().await;
        r.d.publish(&g);
    }
    let s = r.d.snapshot();
    assert!(!s.auto_unlock && !s.unlock_disabled);
}

#[tokio::test]
async fn start_up_migrates_an_older_versions_flag() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg = config(tmp.path());
    std::fs::create_dir_all(cfg.root.join("logs")).unwrap();
    std::fs::write(cfg.root.join("logs/UNLOCK-DISABLED"), "1700000000 x\n").unwrap();
    let d = Daemon::new(cfg);
    let secrets = &d.inner.lock().await.secrets.clone();
    assert!(secrets.disabled().legacy(), "kept as the flag for every device");
    assert!(!d.cfg.root.join("logs/UNLOCK-DISABLED").exists());
    assert!(secrets.flag(&DeviceId::parse(EMULATOR).unwrap()).is_disabled());
}
