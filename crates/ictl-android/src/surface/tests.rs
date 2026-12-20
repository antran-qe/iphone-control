//! The surface against a fake adb server that plays both the device's shell and the agent.

use super::*;
use crate::adb::tests::{FakeAdb, FakeConn, accept_service, packet};
use crate::http::HttpError;
use crate::u2::tests::{Answer, SESSION_ID, SOURCE, STATUS, Seen, in_session, ok_null, read_http, respond};
use ictl_behavior::Caches;
use ictl_behavior::run::{self, TapTarget};
use ictl_protocol::ElementSelector;
use serde_json::json;
use std::sync::atomic::{AtomicBool, Ordering};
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
/// request to the agent by `agent`. Every command and request is recorded.
struct FakeDevice {
    server: FakeAdb,
    shells: Arc<Mutex<Vec<String>>>,
    requests: Arc<Mutex<Vec<Seen>>>,
}

impl FakeDevice {
    async fn start(
        shell: impl Fn(&str) -> String + Send + Sync + 'static,
        agent: impl Fn(&Seen) -> Answer + Send + Sync + 'static,
    ) -> Self {
        let (shells, requests) = (Arc::new(Mutex::new(Vec::new())), Arc::new(Mutex::new(Vec::new())));
        let (shell, agent) = (Arc::new(shell), Arc::new(agent));
        let server = FakeAdb::start({
            let (shells, requests) = (shells.clone(), requests.clone());
            move |mut conn: FakeConn| {
                let (shells, requests, shell, agent) = (shells.clone(), requests.clone(), shell.clone(), agent.clone());
                async move {
                    let service = accept_service(&mut conn).await;
                    if let Some(cmd) = service.strip_prefix("shell,v2,raw:") {
                        shells.lock().unwrap().push(cmd.to_string());
                        let mut wire = packet(1, shell(cmd).as_bytes());
                        wire.extend(packet(3, &[0]));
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
        Self { server, shells, requests }
    }

    /// A surface on the emulator's portrait display, in the session of `session.json`, with
    /// Gboard as its keyboard.
    fn surface(&self) -> AndroidSurface {
        let adb = self.server.adb();
        AndroidSurface {
            client: in_session(adb.clone(), SERIAL),
            adb,
            serial: SERIAL.into(),
            display: Display::parse(EMU_SIZE, EMU_DENSITY, 0).unwrap(),
            ime: Some("com.google.android.inputmethod.latin".into()),
            profile: oem::profiles().iter().find(|p| p.name == "google").unwrap(),
        }
    }

    fn shells(&self) -> Vec<String> {
        self.shells.lock().unwrap().clone()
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
