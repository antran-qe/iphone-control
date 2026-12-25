//! The surface against a fake adb server that plays both the device's shell and the agent.

use super::*;
use crate::adb::tests::{FakeAdb, FakeConn, accept_service_on, packet};
use crate::http::HttpError;
use crate::ops::{AndroidOps, BACK, FocusedField, HOME};
use crate::u2::tests::{Answer, SESSION_ID, SOURCE, STATUS, Seen, in_session, ok_null, read_http, respond};
use ictl_behavior::Caches;
use ictl_behavior::run::{self, TapTarget};
use ictl_protocol::ElementSelector;
use serde_json::json;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::io::AsyncWriteExt;

const SERIAL: &str = "emulator-5554";
const EMU_SIZE: &str = include_str!("../../tests/fixtures/display/emulator-portrait-wm-size.txt");
const EMU_DENSITY: &str = include_str!("../../tests/fixtures/display/emulator-portrait-wm-density.txt");
const EMU_PORTRAIT: &str = include_str!("../../tests/fixtures/display/emulator-portrait-dumpsys-display.txt");
const EMU_LANDSCAPE: &str = include_str!("../../tests/fixtures/display/emulator-landscape-dumpsys-display.txt");
const EMU_WINDOW: &str = include_str!("../../tests/fixtures/system/emulator-unlocked-dumpsys-window.txt");
const EMU_POPUP_WINDOW: &str = include_str!("../../tests/fixtures/system/emulator-popup-dumpsys-window.txt");
const PIXEL_LOCKED_WINDOW: &str = include_str!("../../tests/fixtures/system/pixel-locked-dumpsys-window.txt");
const GETPROP: &str = include_str!("../../tests/fixtures/adb/getprop-emulator.txt");
const SESSION: &str = include_str!("../../tests/fixtures/u2/session.json");
const GBOARD: &str = "com.google.android.inputmethod.latin/com.android.inputmethod.latin.LatinIME\n";
/// The English text of iOS's `TargetDrift::OrientationChanged` (`ictl-daemon/src/tools/input/search.rs:509`).
const ORIENTATION_CHANGED: &str =
    "The screen orientation changed before tapping, not tapped; read the screen or take a screenshot and try again";

/// What [`GEOMETRY_CMD`] prints on the emulator: `wm size`, `wm density`, then `dumpsys display`
/// (unfiltered here, which reads the same).
fn geometry(dumpsys_display: &str) -> String {
    format!("{EMU_SIZE}{EMU_DENSITY}{dumpsys_display}")
}

/// A fake device: each shell command is answered by `shell` (its stdout, exit code 0), each
/// request to the agent by `agent`. Every command and request is recorded, and the connection
/// each went over.
struct FakeDevice {
    server: FakeAdb,
    shells: Arc<Mutex<Vec<String>>>,
    requests: Arc<Mutex<Vec<Seen>>>,
    /// Each stream: the request that chose the device, and the service asked of it.
    routes: Arc<Mutex<Vec<(String, String)>>>,
}

impl FakeDevice {
    async fn start(
        shell: impl Fn(&str) -> String + Send + Sync + 'static,
        agent: impl Fn(&Seen) -> Answer + Send + Sync + 'static,
    ) -> Self {
        Self::start_with_codes(move |cmd| (shell(cmd), 0), agent).await
    }

    /// [`FakeDevice::start`] where `shell` also gives each command's exit code.
    async fn start_with_codes(
        shell: impl Fn(&str) -> (String, u8) + Send + Sync + 'static,
        agent: impl Fn(&Seen) -> Answer + Send + Sync + 'static,
    ) -> Self {
        let (shells, requests) = (Arc::new(Mutex::new(Vec::new())), Arc::new(Mutex::new(Vec::new())));
        let routes = Arc::new(Mutex::new(Vec::new()));
        let (shell, agent) = (Arc::new(shell), Arc::new(agent));
        let server = FakeAdb::start({
            let (shells, requests, routes) = (shells.clone(), requests.clone(), routes.clone());
            move |mut conn: FakeConn| {
                let (shells, requests, shell, agent) = (shells.clone(), requests.clone(), shell.clone(), agent.clone());
                let routes = routes.clone();
                async move {
                    let (route, service) = accept_service_on(&mut conn).await;
                    routes.lock().unwrap().push((route, service.clone()));
                    if let Some(cmd) = service.strip_prefix("shell,v2,raw:") {
                        shells.lock().unwrap().push(cmd.to_string());
                        let (stdout, code) = shell(cmd);
                        let mut wire = packet(1, stdout.as_bytes());
                        wire.extend(packet(3, &[code]));
                        conn.stream.write_all(&wire).await.unwrap();
                    } else {
                        assert_eq!(service, "tcp:6790");
                        let request = read_http(&mut conn.stream).await;
                        requests.lock().unwrap().push(request.clone());
                        respond(&mut conn.stream, agent(&request)).await;
                    }
                }
            }
        })
        .await;
        Self { server, shells, requests, routes }
    }

    /// A surface on the emulator's portrait display, in the session of `session.json`, with
    /// Gboard as its keyboard.
    fn surface(&self) -> AndroidSurface {
        surface_on(self.server.adb(), SERIAL.into())
    }

    fn shells(&self) -> Vec<String> {
        self.shells.lock().unwrap().clone()
    }

    /// The connection each stream went over, by what it asked for: the shell command, or
    /// `tcp:6790` for the agent.
    fn routes(&self) -> Vec<(String, String)> {
        let routes = self.routes.lock().unwrap();
        routes
            .iter()
            .map(|(route, service)| {
                (route.clone(), service.strip_prefix("shell,v2,raw:").unwrap_or(service).to_string())
            })
            .collect()
    }

    /// The requests to the agent's `/actions`: the inputs it was sent.
    fn inputs(&self) -> Vec<serde_json::Value> {
        let actions = format!("/session/{SESSION_ID}/actions");
        let requests = self.requests.lock().unwrap();
        requests
            .iter()
            .filter(|r| r.path == actions)
            .map(|r| r.body.clone().unwrap()["actions"][0]["actions"].clone())
            .collect()
    }

    async fn finish(self) {
        self.server.finish().await;
    }
}

/// [`FakeDevice::surface`] on `target` of the adb server `adb`.
fn surface_on(adb: Adb, target: AdbTarget) -> AndroidSurface {
    AndroidSurface {
        client: in_session(adb.clone(), &target),
        adb,
        target,
        read_target: None,
        display: Display::parse(EMU_SIZE, EMU_DENSITY, 0).unwrap(),
        view_rotation: None,
        ime: Some("com.google.android.inputmethod.latin".into()),
        profile: oem::profiles().iter().find(|p| p.name == "google").unwrap(),
        props: BTreeMap::from([("ro.build.version.release".to_string(), "16".to_string())]),
    }
}

/// A device that is upright and has Settings in front; the agent answers every input.
fn upright(cmd: &str) -> String {
    match cmd {
        GEOMETRY_CMD => geometry(EMU_PORTRAIT),
        WINDOW_CMD => EMU_WINDOW.into(),
        other => panic!("unexpected shell command {other:?}"),
    }
}

/// The agent: the Settings home tree for `source`, `null` for anything else.
fn settings_agent(seen: &Seen) -> Answer {
    if seen.path == format!("/session/{SESSION_ID}/source") { Answer::Json(200, SOURCE.into()) } else { ok_null() }
}

async fn en<F: Future>(f: F) -> F::Output {
    ictl_l10n::scope(ictl_l10n::Lang::En, f).await
}

/// 100 dp at 2.625 px per dp is 262.5 px: rounded to the nearest, as iOS rounds a point to HID
/// units (`f64::round`, `ictl-device/src/hid.rs` `to_hid`), so 263.
#[tokio::test]
async fn tap_converts_dp_to_px() {
    let dev = FakeDevice::start(upright, |_| ok_null()).await;
    let mut s = dev.surface();
    s.tap((100.0, 200.0)).await.unwrap();
    assert_eq!(
        dev.inputs(),
        [json!([
            {"type": "pointerMove", "duration": 0, "x": 263, "y": 525},
            {"type": "pointerDown", "button": 0},
            {"type": "pause", "duration": 50},
            {"type": "pointerUp", "button": 0},
        ])]
    );
    // The conversion needs no read of the device.
    assert!(dev.shells().is_empty());
    dev.finish().await;
}

#[tokio::test]
async fn swipe_converts_dp_to_px_and_seconds_to_ms() {
    let dev = FakeDevice::start(upright, |_| ok_null()).await;
    let mut s = dev.surface();
    s.swipe((100.0, 200.0), (100.0, 100.0), 0.3).await.unwrap();
    assert_eq!(
        dev.inputs(),
        [json!([
            {"type": "pointerMove", "duration": 0, "x": 263, "y": 525},
            {"type": "pointerDown", "button": 0},
            {"type": "pointerMove", "duration": 300, "x": 263, "y": 263},
            {"type": "pointerUp", "button": 0},
        ])]
    );
    dev.finish().await;
}

/// A point on the edge or past it stays on the screen (1080x2424 px), as the HID path clamps it;
/// one that is no number is not sent.
#[tokio::test]
async fn a_tap_stays_on_the_screen() {
    let dev = FakeDevice::start(upright, |_| ok_null()).await;
    let mut s = dev.surface();
    s.tap((411.43, -3.0)).await.unwrap();
    s.tap((500.0, 2000.0)).await.unwrap();
    let points: Vec<_> = dev.inputs().iter().map(|a| (a[0]["x"].clone(), a[0]["y"].clone())).collect();
    assert_eq!(points, [(json!(1079), json!(0)), (json!(1079), json!(2423))]);
    let err = s.tap((f64::NAN, 1.0)).await.unwrap_err();
    assert_eq!(
        err.action.unwrap(),
        ictl_protocol::ActionFailure { delivery: Delivery::NotSent, stage: FailureStage::Preflight }
    );
    let err = s.swipe((1.0, 1.0), (2.0, 2.0), f64::INFINITY).await.unwrap_err();
    assert_eq!(err.action.unwrap().delivery, Delivery::NotSent);
    assert_eq!(dev.inputs().len(), 2, "nothing more was sent");
    dev.finish().await;
}

#[test]
fn input_failures_keep_their_delivery() {
    let stage = |e: U2Error| {
        let a = input_failure(e).action.unwrap();
        (a.delivery, a.stage)
    };
    assert_eq!(
        stage(U2Error::Transport(HttpError::Connect("refused".into()))),
        (Delivery::NotSent, FailureStage::Connect)
    );
    assert_eq!(stage(U2Error::Transport(HttpError::NotSent("x".into()))), (Delivery::NotSent, FailureStage::Connect));
    assert_eq!(stage(U2Error::NoSession), (Delivery::NotSent, FailureStage::Connect));
    assert_eq!(stage(U2Error::Transport(HttpError::Sent("timed out".into()))), (Delivery::Sent, FailureStage::Reply));
    assert_eq!(stage(U2Error::Agent { status: 500, message: "x".into() }), (Delivery::Unknown, FailureStage::Reply));
}

/// A tap the agent answers with an error was sent once, and its failure says it may have landed.
#[tokio::test]
async fn a_failed_tap_is_sent_once() {
    let dev = FakeDevice::start(upright, |_| Answer::Json(500, r#"{"value":{"message":"boom"}}"#.into())).await;
    let err = dev.surface().tap((10.0, 10.0)).await.unwrap_err();
    let action = err.action.unwrap();
    assert_eq!((action.delivery, action.stage), (Delivery::Unknown, FailureStage::Reply));
    assert!(err.message.contains("boom"), "{}", err.message);
    assert_eq!(dev.inputs().len(), 1);
    dev.finish().await;
}

/// `screen()` reads the display every time: a phone turned on its side shows at once.
#[tokio::test]
async fn screen_follows_the_rotation() {
    let landscape = Arc::new(AtomicBool::new(false));
    let dev = FakeDevice::start(
        {
            let landscape = landscape.clone();
            move |cmd| {
                assert_eq!(cmd, GEOMETRY_CMD);
                geometry(if landscape.load(Ordering::SeqCst) { EMU_LANDSCAPE } else { EMU_PORTRAIT })
            }
        },
        |_| ok_null(),
    )
    .await;
    let mut s = dev.surface();
    let portrait = s.screen().await.unwrap();
    assert!(portrait.height > portrait.width, "{portrait:?}");
    landscape.store(true, Ordering::SeqCst);
    let turned = s.screen().await.unwrap();
    assert_eq!((turned.width, turned.height), (portrait.height, portrait.width));
    // A tap after the turn is converted with the turned display: 2424x1080 px.
    s.tap((2000.0, 2000.0)).await.unwrap();
    assert_eq!((dev.inputs()[0][0]["x"].clone(), dev.inputs()[0][0]["y"].clone()), (json!(2423), json!(1079)));
    assert_eq!(dev.shells().len(), 2);
    dev.finish().await;
}

/// A display 0 without its logical display info (`null` for a moment before the window manager
/// sets it) has no rotation: an error, not an upright screen.
#[tokio::test]
async fn a_rotation_that_cannot_be_read_is_an_error() {
    let missing = "  Display 0:\n    mDisplayId=0\n    mOverrideDisplayInfo=null\n";
    let dev = FakeDevice::start(move |_| geometry(missing), settings_agent).await;
    let mut s = dev.surface();
    let err = en(s.screen()).await.unwrap_err();
    assert!(err.message.contains("Cannot read the screen rotation"), "{}", err.message);
    assert_eq!(err.action.unwrap().delivery, Delivery::NotSent);
    let err = en(s.tree()).await.unwrap_err();
    assert!(err.message.contains("Cannot read the screen rotation"), "{}", err.message);
    assert_eq!(err.action, None);
    // The display of the surface is still the one it had: nothing was taken as upright.
    assert_eq!(s.display, Display::parse(EMU_SIZE, EMU_DENSITY, 0).unwrap());
    // A tap by text reads the tree first: it stops there, before any input.
    let sel = ElementSelector::default();
    let target =
        TapTarget { text: "Network & internet", index: 0, max_age: Duration::ZERO, scroll: None, selector: &sel };
    let err = en(run::tap_element(&mut s, &mut Caches::default(), target, &mut || true)).await.unwrap_err();
    assert!(err.message.contains("Cannot read the screen rotation"), "{}", err.message);
    assert_eq!(err.action.unwrap().delivery, Delivery::NotSent);
    assert!(dev.inputs().is_empty(), "no input was sent");
    dev.finish().await;
}

#[tokio::test]
async fn a_display_that_cannot_be_read_says_so_in_both_languages() {
    let dev = FakeDevice::start(|_| format!("Physical density: 420\n{EMU_PORTRAIT}"), |_| ok_null()).await;
    let err = en(dev.surface().screen()).await.unwrap_err();
    assert!(err.message.starts_with("Cannot read the screen size or density: no size"), "{}", err.message);
    let err = ictl_l10n::scope(ictl_l10n::Lang::Zh, dev.surface().screen()).await.unwrap_err();
    assert!(err.message.starts_with("读不懂屏幕尺寸或密度"), "{}", err.message);
    dev.finish().await;
}

/// The tree is mapped with the display read beside it, and names its app.
#[tokio::test]
async fn tree_reads_the_source_with_the_display_now() {
    let dev = FakeDevice::start(upright, settings_agent).await;
    let mut s = dev.surface();
    let tree = s.tree().await.unwrap();
    assert!(tree.elements.iter().any(|e| e.label == "Network & internet"));
    assert_eq!(tree.app_bundle.as_deref(), Some("com.android.settings"));
    let screen = tree.screen.unwrap();
    assert!((screen.width - 1080.0 / 2.625).abs() < 0.01, "{screen:?}");
    assert_eq!(dev.shells(), [GEOMETRY_CMD]);
    dev.finish().await;
}

#[tokio::test]
async fn lock_and_focus_come_from_dumpsys_window() {
    let window = Arc::new(Mutex::new(PIXEL_LOCKED_WINDOW));
    let dev = FakeDevice::start(
        {
            let window = window.clone();
            move |cmd| {
                assert_eq!(cmd, WINDOW_CMD);
                window.lock().unwrap().to_string()
            }
        },
        |_| ok_null(),
    )
    .await;
    let mut s = dev.surface();
    assert_eq!(s.lock_state().await.unwrap(), LockCheck { locked: true, uncertain: false });
    // The shade has the focus over the lock screen: SystemUI, not the app behind it.
    assert_eq!(s.foreground().await.unwrap().as_deref(), Some("com.android.systemui"));
    *window.lock().unwrap() = EMU_WINDOW;
    assert_eq!(s.lock_state().await.unwrap(), LockCheck { locked: false, uncertain: false });
    assert_eq!(s.foreground().await.unwrap().as_deref(), Some("com.android.settings"));
    *window.lock().unwrap() = "  mCurrentFocus=null\n";
    assert_eq!(s.lock_state().await.unwrap(), LockCheck { locked: false, uncertain: true });
    assert_eq!(s.foreground().await.unwrap(), None);
    dev.finish().await;
}

/// Carried from C12: a tree read upright and cached, a phone turned since, a tap allowed to use
/// the cache. `tap_element` must see the turn through `screen()` and tap nothing.
#[tokio::test]
async fn a_cached_upright_tree_is_not_tapped_after_a_turn() {
    let landscape = Arc::new(AtomicBool::new(false));
    let dev = FakeDevice::start(
        {
            let landscape = landscape.clone();
            move |cmd| match cmd {
                GEOMETRY_CMD => geometry(if landscape.load(Ordering::SeqCst) { EMU_LANDSCAPE } else { EMU_PORTRAIT }),
                WINDOW_CMD => EMU_WINDOW.into(),
                other => panic!("unexpected shell command {other:?}"),
            }
        },
        settings_agent,
    )
    .await;
    let mut s = dev.surface();
    let mut c = Caches::default();
    run::tree(&mut s, &mut c, Duration::ZERO).await.unwrap();
    landscape.store(true, Ordering::SeqCst);
    let sel = ElementSelector::default();
    let target = TapTarget {
        text: "Network & internet",
        index: 0,
        max_age: Duration::from_secs(60),
        scroll: None,
        selector: &sel,
    };
    let (msg, missed) = en(run::tap_element(&mut s, &mut c, target, &mut || true)).await.unwrap();
    assert_eq!(msg, ORIENTATION_CHANGED);
    assert!(missed);
    assert!(dev.inputs().is_empty(), "no input was sent");
    // The cached tree was used (one source read), and the foreground was asked before the screen.
    assert_eq!(dev.requests.lock().unwrap().len(), 1);
    assert_eq!(dev.shells(), [GEOMETRY_CMD, WINDOW_CMD, GEOMETRY_CMD]);
    dev.finish().await;
}

/// The same cached tap with the phone still upright and Settings still in front: tapped once.
#[tokio::test]
async fn a_cached_tree_is_tapped_when_nothing_changed() {
    let dev = FakeDevice::start(upright, settings_agent).await;
    let mut s = dev.surface();
    let mut c = Caches::default();
    run::tree(&mut s, &mut c, Duration::ZERO).await.unwrap();
    let sel = ElementSelector::default();
    let target = TapTarget {
        text: "Network & internet",
        index: 0,
        max_age: Duration::from_secs(60),
        scroll: None,
        selector: &sel,
    };
    let (msg, missed) = en(run::tap_element(&mut s, &mut c, target, &mut || true)).await.unwrap();
    assert!(msg.starts_with("Tapped "), "{msg}");
    assert!(!missed);
    assert_eq!(dev.inputs().len(), 1);
    dev.finish().await;
}

/// An app's own popup has the focus (Settings' overflow menu): it is the app's, so a cached tap
/// into the app is not refused as a change of foreground app.
#[tokio::test]
async fn a_cached_tap_goes_through_with_the_apps_own_popup_focused() {
    let dev = FakeDevice::start(
        |cmd| match cmd {
            GEOMETRY_CMD => geometry(EMU_PORTRAIT),
            WINDOW_CMD => EMU_POPUP_WINDOW.into(),
            other => panic!("unexpected shell command {other:?}"),
        },
        settings_agent,
    )
    .await;
    let mut s = dev.surface();
    assert_eq!(s.foreground().await.unwrap().as_deref(), Some("com.android.settings"));
    let mut c = Caches::default();
    run::tree(&mut s, &mut c, Duration::ZERO).await.unwrap();
    let sel = ElementSelector::default();
    let target = TapTarget {
        text: "Network & internet",
        index: 0,
        max_age: Duration::from_secs(60),
        scroll: None,
        selector: &sel,
    };
    let (msg, missed) = en(run::tap_element(&mut s, &mut c, target, &mut || true)).await.unwrap();
    assert!(msg.starts_with("Tapped "), "{msg}");
    assert!(!missed);
    assert_eq!(dev.inputs().len(), 1);
    dev.finish().await;
}

/// The surface's futures can run on the daemon's multi-threaded runtime.
#[test]
fn surface_futures_are_send() {
    fn assert_send<T: Send>(_: T) {}
    fn check(s: &mut AndroidSurface) {
        assert_send(s.tree());
    }
    fn check_loop(s: &mut AndroidSurface, c: &mut Caches) {
        assert_send(run::list_elements(s, c, "", 30, Duration::ZERO));
    }
    let _ = (check, check_loop);
}

/// What a generic tool over `D: AndroidOps` awaits is `Send` too (ruling R6).
#[test]
fn ops_futures_are_send() {
    fn assert_send<T: Send>(_: T) {}
    async fn every_op<D: AndroidOps>(d: &mut D) -> Result<(), Failure> {
        d.long_press((1.0, 2.0), 1.0).await?;
        d.tap_count((1.0, 2.0), 2).await?;
        d.tap_sequence(&[(1.0, 2.0)]).await?;
        d.held_swipe((1.0, 2.0), (3.0, 4.0), 0.5, 0.3).await?;
        d.key(HOME).await?;
        d.focused_field().await?;
        d.set_text("id", "x", true).await?;
        d.input_text_ascii("x").await?;
        d.ime_shown().await?;
        d.shell("true", Duration::from_secs(1)).await?;
        d.install(std::path::Path::new("x.apk")).await?;
        let _ = (d.geometry(), d.device_props().len());
        Ok(())
    }
    fn check<D: AndroidOps>(d: &mut D) {
        assert_send(every_op(d));
    }
    let _ = check::<AndroidSurface>;
}

#[tokio::test]
async fn connect_reads_the_device_and_opens_a_session() {
    let dev = FakeDevice::start(
        |cmd| match cmd {
            "getprop" => GETPROP.into(),
            GEOMETRY_CMD => geometry(EMU_PORTRAIT),
            IME_CMD => GBOARD.into(),
            other => panic!("unexpected shell command {other:?}"),
        },
        |seen| match (seen.method.as_str(), seen.path.as_str()) {
            ("POST", "/session") => Answer::Json(200, SESSION.into()),
            ("GET", "/status") => Answer::Json(200, STATUS.into()),
            _ => ok_null(),
        },
    )
    .await;
    let s = AndroidSurface::connect(dev.server.adb(), SERIAL.into()).await.unwrap();
    assert_eq!(s.ime.as_deref(), Some("com.google.android.inputmethod.latin"));
    assert_eq!(s.display, Display::parse(EMU_SIZE, EMU_DENSITY, 0).unwrap());
    assert_eq!(s.profile.name, "google");
    let paths: Vec<_> = dev.requests.lock().unwrap().iter().map(|r| r.path.clone()).collect();
    assert_eq!(paths, ["/session".to_string(), format!("/session/{SESSION_ID}/appium/settings")]);
    dev.finish().await;
}

#[tokio::test]
async fn connect_fails_without_a_rotation() {
    let dev = FakeDevice::start(
        |cmd| match cmd {
            "getprop" => GETPROP.into(),
            GEOMETRY_CMD => geometry("    mOverrideDisplayInfo=null\n"),
            other => panic!("unexpected shell command {other:?}"),
        },
        |_| ok_null(),
    )
    .await;
    let err = en(AndroidSurface::connect(dev.server.adb(), SERIAL.into())).await.unwrap_err();
    assert!(err.starts_with("Cannot read the screen rotation"), "{err}");
    assert!(dev.requests.lock().unwrap().is_empty(), "no session without a display");
    dev.finish().await;
}

/// `dumpsys display` on the emulator lying on its other side: the landscape fixture with its
/// built-in display's rotation 1 (90°) turned into 3 (270°). The size stays the same.
fn landscape_270() -> String {
    let turned = EMU_LANDSCAPE.replacen(", rotation 1,", ", rotation 3,", 1);
    assert_ne!(turned, EMU_LANDSCAPE, "the fixture names rotation 1");
    turned
}

/// Carried from phase 2: a phone turned from 90° to 270° keeps its size, so the shared loops'
/// size check passes. A tree read at 90°, then a screen read at 270°: nothing is sent.
#[tokio::test]
async fn a_tap_after_a_half_turn_is_refused() {
    let flipped = Arc::new(AtomicBool::new(false));
    let dev = FakeDevice::start(
        {
            let flipped = flipped.clone();
            move |cmd| {
                assert_eq!(cmd, GEOMETRY_CMD);
                geometry(&if flipped.load(Ordering::SeqCst) { landscape_270() } else { EMU_LANDSCAPE.to_string() })
            }
        },
        settings_agent,
    )
    .await;
    let mut s = dev.surface();
    let tree = s.tree().await.unwrap();
    flipped.store(true, Ordering::SeqCst);
    assert_eq!(s.screen().await.unwrap(), tree.screen.unwrap(), "same size after the half turn");

    let turned = "The display turned (90° → 270°), nothing was tapped; read the screen again";
    let refused = |r: Result<(), Failure>| {
        let err = r.unwrap_err();
        assert_eq!(err.message, turned);
        assert_eq!(
            err.action.unwrap(),
            ictl_protocol::ActionFailure { delivery: Delivery::NotSent, stage: FailureStage::Preflight }
        );
    };
    refused(en(s.tap((100.0, 100.0))).await);
    refused(en(s.swipe((100.0, 100.0), (200.0, 100.0), 0.3)).await);
    refused(en(s.long_press((100.0, 100.0), 1.0)).await);
    refused(en(s.tap_count((100.0, 100.0), 2)).await);
    refused(en(s.tap_sequence(&[(100.0, 100.0)])).await);
    refused(en(s.held_swipe((100.0, 100.0), (200.0, 100.0), 0.5, 0.3)).await);
    let err = ictl_l10n::scope(ictl_l10n::Lang::Zh, s.tap((100.0, 100.0))).await.unwrap_err();
    assert_eq!(err.message, "屏幕转了方向（90° → 270°），没有点按；请重新读取界面");
    assert!(dev.inputs().is_empty(), "no input was sent");

    // A tree read in the new rotation lets the tap through.
    s.tree().await.unwrap();
    s.tap((100.0, 100.0)).await.unwrap();
    assert_eq!(dev.inputs().len(), 1);
    dev.finish().await;
}

/// Ruling R4: a screenshot is a view of the screen too. After the half turn, the screen read
/// with a fresh screenshot lets a tap measured on that picture through, without a tree.
#[tokio::test]
async fn a_screenshot_after_a_half_turn_lets_the_tap_through() {
    let flipped = Arc::new(AtomicBool::new(false));
    let dev = FakeDevice::start(
        {
            let flipped = flipped.clone();
            move |cmd| {
                assert_eq!(cmd, GEOMETRY_CMD);
                geometry(&if flipped.load(Ordering::SeqCst) { landscape_270() } else { EMU_LANDSCAPE.to_string() })
            }
        },
        |seen| {
            if seen.path.ends_with("/screenshot") {
                Answer::Json(200, r#"{"value":"iVBORw0KGgoAAAANSUhEUg=="}"#.into())
            } else {
                settings_agent(seen)
            }
        },
    )
    .await;
    let mut s = dev.surface();
    s.tree().await.unwrap();
    flipped.store(true, Ordering::SeqCst);
    s.screen().await.unwrap();
    let err = en(s.tap((100.0, 100.0))).await.unwrap_err();
    assert!(err.message.starts_with("The display turned (90° → 270°)"), "{}", err.message);

    s.screenshot_png().await.unwrap();
    s.tap((100.0, 100.0)).await.unwrap();
    assert_eq!(dev.inputs().len(), 1);
    // The tree was not read again: one `source`, the rest inputs and the screenshot.
    let sources = dev.requests.lock().unwrap().iter().filter(|r| r.path.ends_with("/source")).count();
    assert_eq!(sources, 1);
    dev.finish().await;
}

/// Carried from phase 2 (C14): `settings get` that fails is an error, not "no keyboard".
#[tokio::test]
async fn ime_read_with_exit_code_fails() {
    let dev = FakeDevice::start_with_codes(
        |cmd| match cmd {
            "getprop" => (GETPROP.into(), 0),
            GEOMETRY_CMD => (geometry(EMU_PORTRAIT), 0),
            IME_CMD => (String::new(), 1),
            other => panic!("unexpected shell command {other:?}"),
        },
        |_| ok_null(),
    )
    .await;
    let err = en(AndroidSurface::connect(dev.server.adb(), SERIAL.into())).await.unwrap_err();
    assert!(err.starts_with("Cannot read the current input method"), "{err}");
    assert!(err.contains("exited with 1"), "{err}");
    assert!(dev.requests.lock().unwrap().is_empty(), "no session without the keyboard");
    dev.finish().await;
}

#[tokio::test]
async fn connect_keeps_the_device_properties() {
    let dev = FakeDevice::start(
        |cmd| match cmd {
            "getprop" => GETPROP.into(),
            GEOMETRY_CMD => geometry(EMU_PORTRAIT),
            IME_CMD => GBOARD.into(),
            other => panic!("unexpected shell command {other:?}"),
        },
        |seen| match (seen.method.as_str(), seen.path.as_str()) {
            ("POST", "/session") => Answer::Json(200, SESSION.into()),
            _ => ok_null(),
        },
    )
    .await;
    let s = AndroidSurface::connect(dev.server.adb(), SERIAL.into()).await.unwrap();
    assert_eq!(s.device_props().get("ro.boot.qemu.avd_name").map(String::as_str), Some("Pixel_9a-automation"));
    assert_eq!(s.geometry(), Display::parse(EMU_SIZE, EMU_DENSITY, 0).unwrap().geometry());
    dev.finish().await;
}

/// A long press and a multiple tap go out in px, as one gesture each.
#[tokio::test]
async fn gestures_convert_dp_to_px() {
    let dev = FakeDevice::start(upright, |_| ok_null()).await;
    let mut s = dev.surface();
    s.long_press((100.0, 200.0), 1.5).await.unwrap();
    s.tap_count((100.0, 200.0), 2).await.unwrap();
    let inputs = dev.inputs();
    assert_eq!(inputs.len(), 2);
    assert_eq!(inputs[0][0], json!({"type": "pointerMove", "duration": 0, "x": 263, "y": 525}));
    assert_eq!(inputs[0][2], json!({"type": "pause", "duration": 1500}));
    let downs = inputs[1].as_array().unwrap().iter().filter(|a| a["type"] == "pointerDown").count();
    assert_eq!((inputs[1][0]["x"].clone(), downs), (json!(263), 2));

    // Nothing that is no gesture is sent.
    for err in [
        s.tap_count((1.0, 1.0), 0).await.unwrap_err(),
        s.long_press((1.0, 1.0), f64::NAN).await.unwrap_err(),
        s.long_press((1.0, 1.0), -1.0).await.unwrap_err(),
        s.long_press((f64::INFINITY, 1.0), 1.0).await.unwrap_err(),
    ] {
        assert_eq!(err.action.unwrap().stage, FailureStage::Preflight, "{}", err.message);
    }
    assert_eq!(dev.inputs().len(), 2);
    dev.finish().await;
}

/// A drag and a sequence of taps go out in px, as one gesture each; a hold, a duration or a list
/// of points that is no gesture sends nothing.
#[tokio::test]
async fn drags_and_tap_sequences_convert_dp_to_px() {
    let dev = FakeDevice::start(upright, |_| ok_null()).await;
    let mut s = dev.surface();
    s.held_swipe((100.0, 200.0), (100.0, 100.0), 0.5, 0.3).await.unwrap();
    s.tap_sequence(&[(100.0, 200.0), (10.0, 20.0)]).await.unwrap();
    let inputs = dev.inputs();
    assert_eq!(inputs.len(), 2);
    assert_eq!(
        inputs[0],
        json!([
            {"type": "pointerMove", "duration": 0, "x": 263, "y": 525},
            {"type": "pointerDown", "button": 0},
            {"type": "pause", "duration": 500},
            {"type": "pointerMove", "duration": 300, "x": 263, "y": 263},
            {"type": "pointerUp", "button": 0},
        ])
    );
    let moves: Vec<_> = inputs[1]
        .as_array()
        .unwrap()
        .iter()
        .filter(|a| a["type"] == "pointerMove")
        .map(|a| (a["x"].clone(), a["y"].clone()))
        .collect();
    assert_eq!(moves, [(json!(263), json!(525)), (json!(26), json!(53))]);

    for err in [
        s.held_swipe((1.0, 1.0), (2.0, 2.0), f64::NAN, 0.3).await.unwrap_err(),
        s.held_swipe((1.0, 1.0), (2.0, 2.0), -1.0, 0.3).await.unwrap_err(),
        s.held_swipe((1.0, 1.0), (2.0, 2.0), 0.5, f64::INFINITY).await.unwrap_err(),
        s.held_swipe((f64::NAN, 1.0), (2.0, 2.0), 0.5, 0.3).await.unwrap_err(),
        s.tap_sequence(&[]).await.unwrap_err(),
        s.tap_sequence(&[(1.0, 1.0), (f64::NAN, 1.0)]).await.unwrap_err(),
    ] {
        assert_eq!(err.action.unwrap().stage, FailureStage::Preflight, "{}", err.message);
    }
    assert_eq!(dev.inputs().len(), 2);
    dev.finish().await;
}

#[tokio::test]
async fn key_presses_the_keycode_once() {
    let dev = FakeDevice::start(upright, |_| Answer::Json(500, r#"{"value":{"message":"boom"}}"#.into())).await;
    let mut s = dev.surface();
    let err = s.key(BACK).await.unwrap_err();
    assert_eq!(err.action.unwrap().delivery, Delivery::Unknown);
    let requests = dev.requests.lock().unwrap().clone();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].path, format!("/session/{SESSION_ID}/appium/device/press_keycode"));
    assert_eq!(requests[0].body, Some(json!({"keycode": 4})));
    dev.finish().await;
}

const FIELD_ID: &str = "00000000-0000-0b2e-ffff-ffff000002f0";

/// An agent with one focused field: `password` and the text it holds are given; its hint is
/// "Search settings", and an empty field reads as its hint (as v10.6.6 reads one).
fn field_agent(password: bool, text: &'static str) -> impl Fn(&Seen) -> Answer + Send + Sync + 'static {
    move |seen| {
        let element = format!("/session/{SESSION_ID}/element");
        let field = format!("{element}/{FIELD_ID}");
        let value = match seen.path.strip_prefix(&field) {
            None if seen.path == element => {
                json!({"ELEMENT": FIELD_ID, "element-6066-11e4-a52e-4f735466cecf": FIELD_ID})
            }
            Some("/attribute/className") => json!("android.widget.EditText"),
            Some("/attribute/password") => json!(password.to_string()),
            Some("/attribute/hint") => json!("Search settings"),
            Some("/text") if text.is_empty() => json!("Search settings"),
            Some("/text") => json!(text),
            _ => serde_json::Value::Null,
        };
        Answer::Json(200, json!({"sessionId": SESSION_ID, "value": value}).to_string())
    }
}

#[tokio::test]
async fn focused_field_reads_kind_and_text() {
    let dev = FakeDevice::start(upright, field_agent(false, "wi")).await;
    let field = dev.surface().focused_field().await.unwrap().unwrap();
    assert_eq!(
        field,
        FocusedField { id: FIELD_ID.into(), kind: "TextField".into(), text: "wi".into(), password: false }
    );
    dev.finish().await;

    // A password field; an empty field holds no text, not its hint.
    let dev = FakeDevice::start(upright, field_agent(true, "")).await;
    let field = dev.surface().focused_field().await.unwrap().unwrap();
    assert_eq!((field.kind.as_str(), field.text.as_str(), field.password), ("SecureTextField", "", true));
    dev.finish().await;

    let dev = FakeDevice::start(upright, |_| {
        Answer::Json(404, r#"{"value":{"error":"no such element","message":"An element could not be located"}}"#.into())
    })
    .await;
    assert_eq!(dev.surface().focused_field().await.unwrap(), None);
    dev.finish().await;
}

/// v10.6.6 replaces a field's text whatever `replace` says, so adding to it is done here: what
/// the field holds (not its hint) and the new text, in one `setText`.
#[tokio::test]
async fn set_text_appends_to_what_the_field_holds() {
    let value_path = format!("/session/{SESSION_ID}/element/{FIELD_ID}/value");
    for (holds, want) in [("wi", "wifi"), ("", "fi")] {
        let dev = FakeDevice::start(upright, field_agent(false, holds)).await;
        dev.surface().set_text(FIELD_ID, "fi", false).await.unwrap();
        let requests = dev.requests.lock().unwrap().clone();
        let writes: Vec<_> = requests.iter().filter(|r| r.path == value_path).collect();
        assert_eq!(writes.len(), 1, "{requests:?}");
        assert_eq!(writes[0].body, Some(json!({"text": want, "replace": true})));
        dev.finish().await;
    }

    // Replacing sends the text alone, with no read first.
    let dev = FakeDevice::start(upright, field_agent(false, "old")).await;
    dev.surface().set_text(FIELD_ID, "Xin chào", true).await.unwrap();
    let requests = dev.requests.lock().unwrap().clone();
    assert_eq!(requests.len(), 1, "{requests:?}");
    assert_eq!(requests[0].body, Some(json!({"text": "Xin chào", "replace": true})));
    dev.finish().await;
}

/// An append into a password field would write the mask (`•••`) the field reads as back into the
/// password: refused, and nothing is written.
#[tokio::test]
async fn an_append_to_a_password_field_is_refused() {
    let dev = FakeDevice::start(upright, field_agent(true, "•••")).await;
    let err = en(dev.surface().set_text(FIELD_ID, "x", false)).await.unwrap_err();
    assert_eq!(err.message, "Can't add to a password field through the agent; nothing was typed");
    assert_eq!(
        err.action.unwrap(),
        ictl_protocol::ActionFailure { delivery: Delivery::NotSent, stage: FailureStage::Preflight }
    );
    let requests = dev.requests.lock().unwrap().clone();
    assert!(!requests.iter().any(|r| r.path.ends_with("/value")), "{requests:?}");
    assert!(requests.iter().all(|r| r.method == "GET"), "{requests:?}");
    dev.finish().await;

    // Replacing a password field is not an append: it goes through, unread.
    let dev = FakeDevice::start(upright, field_agent(true, "•••")).await;
    dev.surface().set_text(FIELD_ID, "secret", true).await.unwrap();
    let requests = dev.requests.lock().unwrap().clone();
    assert_eq!(requests.len(), 1, "{requests:?}");
    assert!(requests[0].path.ends_with("/value"));
    dev.finish().await;
}

/// The read before an append fails: nothing was written, and the failure says so.
#[tokio::test]
async fn an_append_whose_read_fails_sends_nothing() {
    let dev = FakeDevice::start(upright, |_| Answer::Json(500, r#"{"value":{"message":"stale"}}"#.into())).await;
    let err = dev.surface().set_text(FIELD_ID, "fi", false).await.unwrap_err();
    assert_eq!(err.action.unwrap().delivery, Delivery::NotSent);
    let requests = dev.requests.lock().unwrap().clone();
    assert!(requests.iter().all(|r| r.method == "GET"), "{requests:?}");
    dev.finish().await;
}

#[tokio::test]
async fn input_text_ascii_quotes_and_refuses_before_sending() {
    let dev = FakeDevice::start(|_| String::new(), |_| ok_null()).await;
    let mut s = dev.surface();
    s.input_text_ascii("a b'c").await.unwrap();
    assert_eq!(dev.shells(), [r"input text 'a%sb'\''c'"]);
    for text in ["Xin chào", "tab\there", "line\n", "100%s"] {
        let err = en(s.input_text_ascii(text)).await.unwrap_err();
        assert_eq!(err.action.unwrap().stage, FailureStage::Preflight, "{text:?}: {}", err.message);
        assert!(err.message.contains("nothing was typed"), "{}", err.message);
    }
    assert_eq!(dev.shells().len(), 1, "nothing more was sent");
    dev.finish().await;

    // `input` that fails may have typed part of the text.
    let dev = FakeDevice::start_with_codes(|_| (String::new(), 1), |_| ok_null()).await;
    let err = dev.surface().input_text_ascii("abc").await.unwrap_err();
    assert_eq!(err.action.unwrap().delivery, Delivery::Unknown);
    assert_eq!(dev.shells().len(), 1);
    dev.finish().await;
}

#[tokio::test]
async fn ime_shown_reads_dumpsys_input_method() {
    let answer = Arc::new(Mutex::new(("    mVisibilityStateComputer:\n      mInputShown=true\n".to_string(), 0u8)));
    let dev = FakeDevice::start_with_codes(
        {
            let answer = answer.clone();
            move |cmd| {
                assert_eq!(cmd, "dumpsys input_method");
                answer.lock().unwrap().clone()
            }
        },
        |_| ok_null(),
    )
    .await;
    let mut s = dev.surface();
    assert!(s.ime_shown().await.unwrap());
    // Older releases print it among other fields on one line.
    *answer.lock().unwrap() = ("  mShowRequested=false mShowForced=false mInputShown=false\n".into(), 0);
    assert!(!s.ime_shown().await.unwrap());
    *answer.lock().unwrap() = ("  mInputShown=true\n".into(), 1);
    assert!(s.ime_shown().await.is_err(), "a failed dumpsys is not an answer");
    *answer.lock().unwrap() = ("  nothing here\n".into(), 0);
    assert!(s.ime_shown().await.is_err(), "a dump without the field is not an answer");
    dev.finish().await;
}

#[tokio::test]
async fn shell_returns_the_output_and_its_code() {
    let dev = FakeDevice::start_with_codes(|_| ("out\n".into(), 3), |_| ok_null()).await;
    let out = dev.surface().shell("pm list packages", Duration::from_secs(5)).await.unwrap();
    assert_eq!((out.text().as_str(), out.code), ("out\n", 3));
    assert_eq!(dev.shells(), ["pm list packages"]);
    dev.finish().await;
}

/// The health check goes through the surface's own session: the agent keeps one session, and
/// one opened by another client would make this one's id unknown to it.
#[tokio::test]
async fn alive_checks_through_the_surfaces_session() {
    let dev = FakeDevice::start(
        |cmd| panic!("unexpected shell command {cmd:?}"),
        |seen| match (seen.method.as_str(), seen.path.as_str()) {
            ("GET", "/status") => Answer::Json(200, STATUS.into()),
            _ => settings_agent(seen),
        },
    )
    .await;
    assert!(dev.surface().alive().await);
    let paths: Vec<_> = dev.requests.lock().unwrap().iter().map(|r| r.path.clone()).collect();
    assert_eq!(paths, ["/status".to_string(), format!("/session/{SESSION_ID}/source")], "no new session");
    dev.finish().await;
}

/// A session the agent no longer knows (another client opened one) is not alive.
#[tokio::test]
async fn alive_is_false_when_the_session_is_gone() {
    let dev = FakeDevice::start(
        |cmd| panic!("unexpected shell command {cmd:?}"),
        |seen| match (seen.method.as_str(), seen.path.as_str()) {
            ("GET", "/status") => Answer::Json(200, STATUS.into()),
            _ => Answer::Json(
                404,
                json!({"sessionId": SESSION_ID, "value": {"error": "invalid session id", "message": "not known"}})
                    .to_string(),
            ),
        },
    )
    .await;
    assert!(!dev.surface().alive().await);
    dev.finish().await;
}

/// An emulator started again on the same port lists the same serial on another transport (3 after 2). A surface
/// opened on transport 2 reaches nothing any more: a key (the shell) and a tap (the agent) are refused, not sent,
/// with adb's words for a device that isn't there, and never sent again by the serial, which is another device now.
#[tokio::test]
async fn stale_transport_id_is_refused_not_sent_to_the_reused_serial() {
    // the transport `SERIAL` is listed on now
    let listed = Arc::new(AtomicU64::new(2));
    // every connection: the request that chose the device, and the service started on it (none when refused)
    let seen = Arc::new(Mutex::new(Vec::<(String, Option<String>)>::new()));
    let server = FakeAdb::start({
        let (listed, seen) = (listed.clone(), seen.clone());
        move |mut conn: FakeConn| {
            let (listed, seen) = (listed.clone(), seen.clone());
            async move {
                let transport = conn.read_request().await;
                let now = listed.load(Ordering::SeqCst);
                if transport != format!("host:transport-id:{now}") && transport != format!("host:transport:{SERIAL}") {
                    let gone = transport.strip_prefix("host:transport-id:").expect("a transport id or the serial");
                    conn.fail(&format!("no device with transport id '{gone}'")).await;
                    seen.lock().unwrap().push((transport, None));
                    return;
                }
                conn.okay().await;
                let service = conn.read_request().await;
                conn.okay().await;
                seen.lock().unwrap().push((transport, Some(service.clone())));
                if service.starts_with("shell,v2") {
                    let mut close = [0u8; 5];
                    tokio::io::AsyncReadExt::read_exact(&mut conn.stream, &mut close).await.unwrap();
                    conn.stream.write_all(&packet(3, &[0])).await.unwrap();
                } else {
                    assert_eq!(service, "tcp:6790");
                    read_http(&mut conn.stream).await;
                    respond(&mut conn.stream, ok_null()).await;
                }
            }
        }
    })
    .await;
    let mut s = surface_on(server.adb(), AdbTarget::Transport { id: 2, serial: SERIAL.into() });
    s.shell("input keyevent 4", Duration::from_secs(5)).await.unwrap();
    s.tap((100.0, 100.0)).await.unwrap();

    listed.store(3, Ordering::SeqCst);
    let key = en(s.shell("input keyevent 4", Duration::from_secs(5))).await.unwrap_err();
    let tap = en(s.tap((100.0, 100.0))).await.unwrap_err();
    for err in [key, tap] {
        let not_sent = ictl_protocol::ActionFailure { delivery: Delivery::NotSent, stage: FailureStage::Connect };
        assert_eq!(err.action, Some(not_sent), "{}", err.message);
        assert!(err.message.contains("device 'emulator-5554' not found"), "{}", err.message);
    }
    server.finish().await;
    let seen = seen.lock().unwrap();
    assert!(seen.iter().all(|(transport, _)| transport == "host:transport-id:2"), "never by the serial: {seen:?}");
    let sent: Vec<_> = seen.iter().filter_map(|(_, service)| service.as_deref()).collect();
    assert_eq!(sent, ["shell,v2,raw:input keyevent 4", "tcp:6790"], "only before the restart: {seen:?}");
    assert_eq!(seen.len(), 4, "{seen:?}");
}

/// The agent's connection (Wi-Fi) and the USB one of the same phone, as adb lists them.
const AGENT_ROUTE: &str = "host:transport-id:2";
const USB_ROUTE: &str = "host:transport-id:1";

/// A surface whose agent runs over Wi-Fi and whose reads go over USB.
fn reading_over_usb(dev: &FakeDevice) -> AndroidSurface {
    let mut s = surface_on(dev.server.adb(), AdbTarget::new("192.0.2.10:5555", Some(2)));
    s.set_read_target(Some(AdbTarget::new("0A1B2C3D4E5F", Some(1))));
    s
}

#[tokio::test]
async fn shell_reads_follow_the_read_target() {
    let dev = FakeDevice::start(upright, settings_agent).await;
    let mut s = reading_over_usb(&dev);
    assert_eq!(s.read_target(), AdbTarget::new("0A1B2C3D4E5F", Some(1)));
    s.tree().await.unwrap();
    let mut routes = dev.routes();
    routes.sort();
    assert_eq!(
        routes,
        [(USB_ROUTE.to_string(), GEOMETRY_CMD.to_string()), (USB_ROUTE.to_string(), "tcp:6790".to_string())]
    );
    dev.finish().await;
}

#[tokio::test]
async fn typing_goes_to_the_agent_target() {
    let dev = FakeDevice::start(|_| String::new(), |_| ok_null()).await;
    let mut s = reading_over_usb(&dev);
    s.input_text_ascii("abc").await.unwrap();
    assert_eq!(dev.routes(), [(AGENT_ROUTE.to_string(), "input text 'abc'".to_string())]);
    dev.finish().await;
}

/// adb refusing the USB connection (the cable just pulled) sends the read to the agent's
/// connection, once.
#[tokio::test]
async fn a_shell_read_refused_on_the_read_target_runs_on_the_agent_target() {
    let routes = Arc::new(Mutex::new(Vec::new()));
    let server = FakeAdb::start({
        let routes = routes.clone();
        move |mut conn: FakeConn| {
            let routes = routes.clone();
            async move {
                let route = conn.read_request().await;
                routes.lock().unwrap().push(route.clone());
                if route == USB_ROUTE {
                    conn.fail("device offline").await;
                    return;
                }
                conn.okay().await;
                assert_eq!(conn.read_request().await, format!("shell,v2,raw:{WINDOW_CMD}"));
                conn.okay().await;
                let mut close = [0u8; 5];
                tokio::io::AsyncReadExt::read_exact(&mut conn.stream, &mut close).await.unwrap();
                let mut wire = packet(1, EMU_WINDOW.as_bytes());
                wire.extend(packet(3, &[0]));
                conn.stream.write_all(&wire).await.unwrap();
            }
        }
    })
    .await;
    let mut s = surface_on(server.adb(), AdbTarget::new("192.0.2.10:5555", Some(2)));
    s.set_read_target(Some(AdbTarget::new("0A1B2C3D4E5F", Some(1))));
    assert_eq!(s.lock_state().await.unwrap(), LockCheck { locked: false, uncertain: false });
    assert_eq!(*routes.lock().unwrap(), [USB_ROUTE, AGENT_ROUTE]);
    server.finish().await;
}
