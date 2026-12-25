//! The client against a fake adb server whose `tcp:6790` stream speaks HTTP like the agent.

use super::*;
use crate::adb::tests::{FakeAdb, FakeConn};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const SERIAL: &str = "emulator-5554";
pub(crate) const STATUS: &str = include_str!("../../tests/fixtures/u2/status.json");
const SESSION: &str = include_str!("../../tests/fixtures/u2/session.json");
pub(crate) const SOURCE: &str = include_str!("../../tests/fixtures/u2/source-settings.json");
/// The session id in `session.json`.
pub(crate) const SESSION_ID: &str = "40e9a3b3-76b6-4940-8397-dcee91d2f85c";

/// One HTTP request the fake agent received.
#[derive(Debug, Clone)]
pub(crate) struct Seen {
    pub(crate) method: String,
    pub(crate) path: String,
    pub(crate) body: Option<Value>,
}

/// What the fake agent does with a request: answer with a status and a body, say nothing, hang
/// up at once, or hang up halfway through an answer (a cable pulled mid-read).
pub(crate) enum Answer {
    Json(u16, String),
    Silent,
    Close,
    Cut,
}

/// Read one HTTP request off the socket: the head, then a `Content-Length` body.
pub(crate) async fn read_http(stream: &mut TcpStream) -> Seen {
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        let mut byte = [0u8; 1];
        stream.read_exact(&mut byte).await.expect("request head");
        head.push(byte[0]);
    }
    let head = String::from_utf8(head).unwrap();
    let mut lines = head.lines();
    let mut start = lines.next().unwrap().split(' ');
    let (method, path) = (start.next().unwrap().to_string(), start.next().unwrap().to_string());
    assert!(head.contains("\r\nConnection: close\r\n"), "{head}");
    let len: usize = lines
        .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse().unwrap()))
        .unwrap_or(0);
    let mut body = vec![0u8; len];
    stream.read_exact(&mut body).await.expect("request body");
    let body = (len > 0).then(|| serde_json::from_slice(&body).expect("request body is JSON"));
    Seen { method, path, body }
}

/// Write `answer` to the client, or for [`Answer::Silent`] hold the stream until it hangs up.
pub(crate) async fn respond(stream: &mut TcpStream, answer: Answer) {
    match answer {
        Answer::Json(status, body) => {
            let head = format!(
                "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
                body.len()
            );
            stream.write_all(head.as_bytes()).await.unwrap();
            stream.write_all(body.as_bytes()).await.unwrap();
        }
        Answer::Silent => {
            // Hold the stream until the client gives up and hangs up.
            let mut rest = Vec::new();
            let _ = stream.read_to_end(&mut rest).await;
        }
        // The request was read whole; dropping the stream closes it with nothing written.
        Answer::Close => {}
        // A head that announces more body than comes, then the stream closes.
        Answer::Cut => {
            let head = "HTTP/1.1 200 X\r\nContent-Type: application/json\r\nContent-Length: 100\r\n\r\n{\"val";
            stream.write_all(head.as_bytes()).await.unwrap();
        }
    }
}

/// A client of the agent on `serial` through `adb` that already holds the session of
/// `session.json`.
pub(crate) fn in_session(adb: Adb, target: impl Into<AdbTarget>) -> U2Client {
    let client = U2Client::new(adb, target.into());
    *client.session.lock().unwrap() = Some(SESSION_ID.into());
    client
}

/// A fake adb server whose every connection asks for `tcp:6790` on [`SERIAL`] and then carries
/// one HTTP request, answered by `answer`. Every request is recorded, answered or not.
pub(crate) struct FakeU2 {
    server: FakeAdb,
    seen: Arc<Mutex<Vec<Seen>>>,
    /// The request that chose the device of each stream to the agent, in the order they opened.
    routes: Arc<Mutex<Vec<String>>>,
}

impl FakeU2 {
    pub(crate) async fn start(answer: impl Fn(&Seen) -> Answer + Send + Sync + 'static) -> Self {
        Self::routed(move |route, seen| {
            assert_eq!(route, format!("host:transport:{SERIAL}"));
            answer(seen)
        })
        .await
    }

    /// [`FakeU2::start`] on any device: `answer` is also given the request that chose the device
    /// of the stream (`host:transport-id:<id>`, ...), and [`FakeU2::routes`] records it.
    pub(crate) async fn routed(answer: impl Fn(&str, &Seen) -> Answer + Send + Sync + 'static) -> Self {
        let (seen, routes) = (Arc::new(Mutex::new(Vec::new())), Arc::new(Mutex::new(Vec::new())));
        let answer = Arc::new(answer);
        let server = FakeAdb::start({
            let (seen, routes) = (seen.clone(), routes.clone());
            move |mut conn: FakeConn| {
                let (seen, routes, answer) = (seen.clone(), routes.clone(), answer.clone());
                async move {
                    let route = conn.read_request().await;
                    conn.okay().await;
                    assert_eq!(conn.read_request().await, "tcp:6790");
                    conn.okay().await;
                    routes.lock().unwrap().push(route.clone());
                    let request = read_http(&mut conn.stream).await;
                    seen.lock().unwrap().push(request.clone());
                    respond(&mut conn.stream, answer(&route, &request)).await;
                }
            }
        })
        .await;
        Self { server, seen, routes }
    }

    /// The request that chose the device of each stream opened so far.
    pub(crate) fn routes(&self) -> Vec<String> {
        self.routes.lock().unwrap().clone()
    }

    pub(crate) fn client(&self) -> U2Client {
        U2Client::new(self.server.adb(), SERIAL.into())
    }

    /// A client that already holds the session of `session.json`.
    pub(crate) fn client_in_session(&self) -> U2Client {
        in_session(self.server.adb(), SERIAL)
    }

    pub(crate) fn seen(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }

    pub(crate) fn adb(&self) -> Adb {
        self.server.adb()
    }

    pub(crate) async fn finish(self) {
        self.server.finish().await;
    }
}

pub(crate) fn ok_null() -> Answer {
    Answer::Json(200, format!(r#"{{"sessionId":"{SESSION_ID}","value":null}}"#))
}

#[tokio::test]
async fn status_reads_ready() {
    let fake = FakeU2::start(|_| Answer::Json(200, STATUS.into())).await;
    assert!(fake.client().status().await.unwrap());
    let seen = fake.seen();
    assert_eq!(seen.len(), 1);
    assert_eq!((seen[0].method.as_str(), seen[0].path.as_str(), &seen[0].body), ("GET", "/status", &None));
    fake.finish().await;

    let fake = FakeU2::start(|_| Answer::Json(200, r#"{"value":{"ready":false}}"#.into())).await;
    assert!(!fake.client().status().await.unwrap());
    fake.finish().await;
}

#[tokio::test]
async fn refused_before_write_is_not_sent() {
    // Bind to learn a free port, then close it so nothing listens there.
    let addr = TcpListener::bind("127.0.0.1:0").await.unwrap().local_addr().unwrap();
    let client = U2Client::new(Adb::new(addr), SERIAL.into());
    *client.session.lock().unwrap() = Some(SESSION_ID.into());
    let err = client.tap(10, 20).await.unwrap_err();
    assert!(matches!(err, U2Error::Transport(HttpError::Connect(_))), "{err:?}");
    assert_eq!(err.delivery(), Delivery::NotSent);
}

#[tokio::test]
async fn agent_port_refused_by_adb_is_not_sent() {
    let server = FakeAdb::start(|mut conn| async move {
        assert_eq!(conn.read_request().await, format!("host:transport:{SERIAL}"));
        conn.okay().await;
        assert_eq!(conn.read_request().await, "tcp:6790");
        conn.fail("closed").await;
    })
    .await;
    let client = U2Client::new(server.adb(), SERIAL.into());
    *client.session.lock().unwrap() = Some(SESSION_ID.into());
    let err = client.tap(10, 20).await.unwrap_err();
    assert!(matches!(&err, U2Error::Transport(HttpError::Connect(m)) if m.contains("closed")), "{err:?}");
    assert_eq!(err.delivery(), Delivery::NotSent);
    server.finish().await;
}

#[tokio::test]
async fn agent_stream_opened_after_the_budget_sends_nothing() {
    let connections = Arc::new(Mutex::new(0));
    let server = FakeAdb::start({
        let connections = connections.clone();
        move |mut conn| {
            *connections.lock().unwrap() += 1;
            async move {
                assert_eq!(conn.read_request().await, format!("host:transport:{SERIAL}"));
                conn.okay().await;
                assert_eq!(conn.read_request().await, "tcp:6790");
                // The stream opens only after the client's whole budget is spent.
                tokio::time::sleep(Duration::from_millis(600)).await;
                let _ = conn.stream.write_all(b"OKAY").await;
                let mut http = Vec::new();
                let _ = conn.stream.read_to_end(&mut http).await;
                assert!(http.is_empty(), "{:?}", String::from_utf8_lossy(&http));
            }
        }
    })
    .await;
    let mut client = U2Client::new(server.adb(), SERIAL.into());
    *client.session.lock().unwrap() = Some(SESSION_ID.into());
    client.timeouts.call = Duration::from_millis(300);
    let err = client.tap(1, 2).await.unwrap_err();
    assert!(matches!(err, U2Error::Transport(HttpError::Connect(_))), "{err:?}");
    assert_eq!(err.delivery(), Delivery::NotSent);
    server.finish().await;
    assert_eq!(*connections.lock().unwrap(), 1);
}

#[tokio::test]
async fn tap_writes_one_actions_request() {
    let fake = FakeU2::start(|_| ok_null()).await;
    fake.client_in_session().tap(262, 525).await.unwrap();
    let seen = fake.seen();
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert_eq!(seen[0].method, "POST");
    assert_eq!(seen[0].path, format!("/session/{SESSION_ID}/actions"));
    let body = seen[0].body.clone().unwrap();
    assert_eq!(
        body,
        json!({"actions": [{
            "type": "pointer",
            "id": "finger1",
            "parameters": {"pointerType": "touch"},
            "actions": [
                {"type": "pointerMove", "duration": 0, "x": 262, "y": 525},
                {"type": "pointerDown", "button": 0},
                {"type": "pause", "duration": 50},
                {"type": "pointerUp", "button": 0},
            ],
        }]})
    );
    fake.finish().await;
}

#[tokio::test]
async fn tap_timeout_after_write_is_sent_and_not_retried() {
    let fake = FakeU2::start(|_| Answer::Silent).await;
    let mut client = fake.client_in_session();
    client.timeouts.call = Duration::from_millis(300);
    let err = client.tap(1, 2).await.unwrap_err();
    assert!(matches!(err, U2Error::Transport(HttpError::Sent(_))), "{err:?}");
    assert_eq!(err.delivery(), Delivery::Sent);
    // One request, and the client hung up without sending another.
    assert_eq!(fake.seen().len(), 1);
    fake.finish().await;
}

#[tokio::test]
async fn swipe_writes_one_actions_request() {
    let fake = FakeU2::start(|_| ok_null()).await;
    fake.client_in_session().swipe((100, 1500), (100, 500), 200).await.unwrap();
    let seen = fake.seen();
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert_eq!(seen[0].path, format!("/session/{SESSION_ID}/actions"));
    assert_eq!(
        seen[0].body.as_ref().unwrap()["actions"][0]["actions"],
        json!([
            {"type": "pointerMove", "duration": 0, "x": 100, "y": 1500},
            {"type": "pointerDown", "button": 0},
            {"type": "pointerMove", "duration": 200, "x": 100, "y": 500},
            {"type": "pointerUp", "button": 0},
        ])
    );
    fake.finish().await;
}

/// A drag: the finger rests at the start for the hold, then moves, in one request.
#[tokio::test]
async fn held_swipe_rests_before_it_moves() {
    let fake = FakeU2::start(|_| ok_null()).await;
    fake.client_in_session().held_swipe((100, 1500), (300, 500), 600, 400).await.unwrap();
    let seen = fake.seen();
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert_eq!(seen[0].path, format!("/session/{SESSION_ID}/actions"));
    assert_eq!(
        seen[0].body.as_ref().unwrap()["actions"][0]["actions"],
        json!([
            {"type": "pointerMove", "duration": 0, "x": 100, "y": 1500},
            {"type": "pointerDown", "button": 0},
            {"type": "pause", "duration": 600},
            {"type": "pointerMove", "duration": 400, "x": 300, "y": 500},
            {"type": "pointerUp", "button": 0},
        ])
    );
    fake.finish().await;
}

/// Several points tapped one after the other, one finger, one request.
#[tokio::test]
async fn tap_sequence_is_one_gesture() {
    let fake = FakeU2::start(|_| ok_null()).await;
    fake.client_in_session().tap_sequence(&[(10, 20), (30, 40)]).await.unwrap();
    let seen = fake.seen();
    assert_eq!(seen.len(), 1, "one request: {seen:?}");
    assert_eq!(
        seen[0].body.as_ref().unwrap()["actions"][0]["actions"],
        json!([
            {"type": "pointerMove", "duration": 0, "x": 10, "y": 20},
            {"type": "pointerDown", "button": 0},
            {"type": "pause", "duration": 50},
            {"type": "pointerUp", "button": 0},
            {"type": "pause", "duration": SEQUENCE_GAP_MS},
            {"type": "pointerMove", "duration": 0, "x": 30, "y": 40},
            {"type": "pointerDown", "button": 0},
            {"type": "pause", "duration": 50},
            {"type": "pointerUp", "button": 0},
        ])
    );
    assert_eq!(SEQUENCE_GAP_MS, 40, "the iOS daemon's gap");
    fake.finish().await;
}

#[tokio::test]
async fn session_settings_sent_once() {
    let fake = FakeU2::start(|seen| match (seen.method.as_str(), seen.path.as_str()) {
        ("POST", "/session") => Answer::Json(200, SESSION.into()),
        _ => ok_null(),
    })
    .await;
    let client = fake.client();
    client.new_session().await.unwrap();
    let seen = fake.seen();
    assert_eq!(seen.len(), 2, "{seen:?}");
    assert_eq!((seen[0].method.as_str(), seen[0].path.as_str()), ("POST", "/session"));
    assert_eq!(seen[0].body, Some(json!({"capabilities": {"alwaysMatch": {}, "firstMatch": [{}]}})));
    assert_eq!(seen[1].method, "POST");
    assert_eq!(seen[1].path, format!("/session/{SESSION_ID}/appium/settings"));
    assert_eq!(
        seen[1].body,
        Some(json!({"settings": {"waitForIdleTimeout": 0, "waitForSelectorTimeout": 0, "enableMultiWindows": true}}))
    );
    // The session is kept: the next call uses it.
    assert_eq!(client.session.lock().unwrap().as_deref(), Some(SESSION_ID));
    fake.finish().await;
}

#[tokio::test]
async fn agent_500_keeps_message() {
    let fake = FakeU2::start(|_| {
        Answer::Json(
            500,
            r#"{"value":{"error":"unknown error","message":"Timed out waiting for the root AccessibilityNodeInfo","stacktrace":"..."}}"#
                .into(),
        )
    })
    .await;
    let err = fake.client_in_session().source(Duration::from_secs(5)).await.unwrap_err();
    match &err {
        U2Error::Agent { status: 500, message } => assert!(message.contains("root AccessibilityNodeInfo"), "{message}"),
        other => panic!("{other:?}"),
    }
    assert_eq!(err.delivery(), Delivery::Unknown);
    fake.finish().await;
}

#[tokio::test]
async fn answer_that_is_not_json_is_an_agent_error() {
    let fake = FakeU2::start(|_| Answer::Json(502, "<html>bad gateway</html>".into())).await;
    let err = fake.client().status().await.unwrap_err();
    assert!(matches!(&err, U2Error::Agent { status: 502, message } if message.contains("bad gateway")), "{err:?}");
    fake.finish().await;
}

#[tokio::test]
async fn source_returns_the_xml() {
    let fake = FakeU2::start(|_| Answer::Json(200, SOURCE.into())).await;
    let xml = fake.client_in_session().source(Duration::from_secs(5)).await.unwrap();
    assert!(xml.contains("<hierarchy"), "{}", &xml[..200]);
    assert!(xml.contains("Network &amp; internet"));
    let seen = fake.seen();
    assert_eq!((seen[0].method.as_str(), seen[0].path.clone()), ("GET", format!("/session/{SESSION_ID}/source")));
    fake.finish().await;
}

#[tokio::test]
async fn source_timeout_is_the_callers() {
    let fake = FakeU2::start(|_| Answer::Silent).await;
    let started = std::time::Instant::now();
    let err = fake.client_in_session().source(Duration::from_millis(300)).await.unwrap_err();
    assert!(matches!(err, U2Error::Transport(HttpError::Sent(_))), "{err:?}");
    assert!(started.elapsed() < Duration::from_secs(3), "{:?}", started.elapsed());
    fake.finish().await;
}

#[tokio::test]
async fn screenshot_decodes_the_png() {
    // 8 bytes of PNG signature and a little more, base64.
    let png: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR";
    let encoded = "iVBORw0KGgoAAAANSUhEUg==";
    let fake = FakeU2::start(move |_| Answer::Json(200, format!(r#"{{"value":"{encoded}"}}"#))).await;
    assert_eq!(fake.client_in_session().screenshot().await.unwrap(), png);
    assert_eq!(fake.seen()[0].path, format!("/session/{SESSION_ID}/screenshot"));
    fake.finish().await;
}

#[tokio::test]
async fn device_info_returns_the_value() {
    let fake =
        FakeU2::start(|_| Answer::Json(200, r#"{"value":{"apiVersion":"36","displayDensity":420}}"#.into())).await;
    let info = fake.client_in_session().device_info().await.unwrap();
    assert_eq!(info, json!({"apiVersion": "36", "displayDensity": 420}));
    assert_eq!(fake.seen()[0].path, format!("/session/{SESSION_ID}/appium/device/info"));
    fake.finish().await;
}

#[tokio::test]
async fn calls_without_a_session_send_nothing() {
    let fake = FakeU2::start(|_| ok_null()).await;
    let client = fake.client();
    let err = client.tap(1, 2).await.unwrap_err();
    assert!(matches!(err, U2Error::NoSession), "{err:?}");
    assert_eq!(err.delivery(), Delivery::NotSent);
    assert!(matches!(client.source(Duration::from_secs(1)).await, Err(U2Error::NoSession)));
    assert!(matches!(client.settings(&json!({})).await, Err(U2Error::NoSession)));
    assert!(fake.seen().is_empty());
    fake.finish().await;
}

/// The agent's answer when a search finds nothing (v10.6.6, status 404).
const NO_SUCH_ELEMENT: &str = r#"{"value":{"error":"no such element","message":"An element could not be located on the page using the given search parameters","stacktrace":"..."}}"#;
/// An element id as v10.6.6 gives it.
const ELEMENT_ID: &str = "00000000-0000-0b2e-ffff-ffff000002f0";

#[tokio::test]
async fn find_focused_uses_uiautomator_selector() {
    let found =
        format!(r#"{{"value":{{"ELEMENT":"{ELEMENT_ID}","element-6066-11e4-a52e-4f735466cecf":"{ELEMENT_ID}"}}}}"#);
    let fake = FakeU2::start(move |_| Answer::Json(200, found.clone())).await;
    assert_eq!(fake.client_in_session().find_focused().await.unwrap().as_deref(), Some(ELEMENT_ID));
    let seen = fake.seen();
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert_eq!((seen[0].method.as_str(), seen[0].path.clone()), ("POST", format!("/session/{SESSION_ID}/element")));
    assert_eq!(
        seen[0].body,
        Some(json!({"strategy": "-android uiautomator", "selector": "new UiSelector().focused(true)"}))
    );
    fake.finish().await;

    // Nothing has the focus: not an error.
    let fake = FakeU2::start(|_| Answer::Json(404, NO_SUCH_ELEMENT.into())).await;
    assert_eq!(fake.client_in_session().find_focused().await.unwrap(), None);
    fake.finish().await;

    // Any other error stays one.
    let fake =
        FakeU2::start(|_| Answer::Json(500, r#"{"value":{"error":"unknown error","message":"boom"}}"#.into())).await;
    let err = fake.client_in_session().find_focused().await.unwrap_err();
    assert!(matches!(&err, U2Error::Agent { status: 500, message } if message == "boom"), "{err:?}");
    fake.finish().await;
}

#[tokio::test]
async fn element_reads_use_the_element_paths() {
    let fake = FakeU2::start(|seen| {
        let value = if seen.path.ends_with("/attribute/className") {
            json!("android.widget.EditText")
        } else if seen.path.ends_with("/attribute/selection-start") {
            Value::Null
        } else {
            json!("wifi")
        };
        Answer::Json(200, json!({"sessionId": SESSION_ID, "value": value}).to_string())
    })
    .await;
    let client = fake.client_in_session();
    assert_eq!(client.element_attr(ELEMENT_ID, "className").await.unwrap(), "android.widget.EditText");
    assert_eq!(client.element_attr(ELEMENT_ID, "selection-start").await.unwrap(), "");
    assert_eq!(client.element_text(ELEMENT_ID).await.unwrap(), "wifi");
    let paths: Vec<_> = fake.seen().iter().map(|s| (s.method.clone(), s.path.clone())).collect();
    let element = format!("/session/{SESSION_ID}/element/{ELEMENT_ID}");
    assert_eq!(
        paths,
        [
            ("GET".to_string(), format!("{element}/attribute/className")),
            ("GET".to_string(), format!("{element}/attribute/selection-start")),
            ("GET".to_string(), format!("{element}/text")),
        ]
    );
    fake.finish().await;
}

/// An id that would change the path is not sent.
#[tokio::test]
async fn an_element_id_that_is_not_one_sends_nothing() {
    let fake = FakeU2::start(|_| ok_null()).await;
    let client = fake.client_in_session();
    for id in ["", "../source", "a b", "a?b"] {
        let err = client.set_value(id, "x", true).await.unwrap_err();
        assert_eq!(err.delivery(), Delivery::NotSent, "{id:?}: {err:?}");
    }
    assert!(fake.seen().is_empty());
    fake.finish().await;
}

#[tokio::test]
async fn set_value_sends_replace_flag() {
    let fake = FakeU2::start(|_| ok_null()).await;
    let client = fake.client_in_session();
    client.set_value(ELEMENT_ID, "Xin chào", true).await.unwrap();
    client.set_value(ELEMENT_ID, "wifi", false).await.unwrap();
    let seen = fake.seen();
    assert_eq!(seen.len(), 2, "{seen:?}");
    for s in &seen {
        assert_eq!(
            (s.method.as_str(), s.path.clone()),
            ("POST", format!("/session/{SESSION_ID}/element/{ELEMENT_ID}/value"))
        );
    }
    assert_eq!(seen[0].body, Some(json!({"text": "Xin chào", "replace": true})));
    assert_eq!(seen[1].body, Some(json!({"text": "wifi", "replace": false})));
    fake.finish().await;
}

#[tokio::test]
async fn press_keycode_body() {
    let fake = FakeU2::start(|_| ok_null()).await;
    fake.client_in_session().press_keycode(66).await.unwrap();
    let seen = fake.seen();
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert_eq!(
        (seen[0].method.as_str(), seen[0].path.clone()),
        ("POST", format!("/session/{SESSION_ID}/appium/device/press_keycode"))
    );
    assert_eq!(seen[0].body, Some(json!({"keycode": 66})));
    fake.finish().await;
}

#[tokio::test]
async fn long_press_holds_for_ms() {
    let fake = FakeU2::start(|_| ok_null()).await;
    fake.client_in_session().long_press(262, 525, 1500).await.unwrap();
    let seen = fake.seen();
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert_eq!(seen[0].path, format!("/session/{SESSION_ID}/actions"));
    assert_eq!(
        seen[0].body.as_ref().unwrap()["actions"][0]["actions"],
        json!([
            {"type": "pointerMove", "duration": 0, "x": 262, "y": 525},
            {"type": "pointerDown", "button": 0},
            {"type": "pause", "duration": 1500},
            {"type": "pointerUp", "button": 0},
        ])
    );
    fake.finish().await;
}

#[tokio::test]
async fn tap_count_is_one_gesture() {
    let fake = FakeU2::start(|_| ok_null()).await;
    fake.client_in_session().tap_count(262, 525, 3).await.unwrap();
    let seen = fake.seen();
    assert_eq!(seen.len(), 1, "one request: {seen:?}");
    assert_eq!(seen[0].path, format!("/session/{SESSION_ID}/actions"));
    let tap = |last: bool| {
        let mut t = vec![
            json!({"type": "pointerDown", "button": 0}),
            json!({"type": "pause", "duration": 50}),
            json!({"type": "pointerUp", "button": 0}),
        ];
        if !last {
            t.push(json!({"type": "pause", "duration": MULTI_TAP_GAP_MS}));
        }
        t
    };
    let mut want = vec![json!({"type": "pointerMove", "duration": 0, "x": 262, "y": 525})];
    want.extend(tap(false));
    want.extend(tap(false));
    want.extend(tap(true));
    assert_eq!(seen[0].body.as_ref().unwrap()["actions"][0]["actions"], Value::Array(want));
    assert_eq!(MULTI_TAP_GAP_MS, 80);
    fake.finish().await;
}

/// The agent hangs up after reading the request: the key may have been pressed. One request,
/// and the error says so, by the rules of every other call.
#[tokio::test]
async fn failed_keycode_is_sent_once() {
    let fake = FakeU2::start(|_| Answer::Close).await;
    let err = fake.client_in_session().press_keycode(4).await.unwrap_err();
    assert!(matches!(err, U2Error::Transport(HttpError::Sent(_))), "{err:?}");
    assert_eq!(err.delivery(), Delivery::Sent);
    assert_eq!(fake.seen().len(), 1);
    fake.finish().await;

    // An error answer is `Unknown`, and is not retried either.
    let fake = FakeU2::start(|_| Answer::Json(500, r#"{"value":{"message":"boom"}}"#.into())).await;
    let err = fake.client_in_session().press_keycode(4).await.unwrap_err();
    assert_eq!(err.delivery(), Delivery::Unknown);
    assert_eq!(fake.seen().len(), 1);
    fake.finish().await;
}

#[test]
fn delivery_follows_the_error() {
    let sent = U2Error::Transport(HttpError::Sent("timed out".into()));
    assert_eq!(sent.delivery(), Delivery::Sent);
    assert_eq!(U2Error::Transport(HttpError::NotSent("x".into())).delivery(), Delivery::NotSent);
    assert_eq!(U2Error::Transport(HttpError::Connect("x".into())).delivery(), Delivery::NotSent);
    assert_eq!(U2Error::Agent { status: 500, message: "x".into() }.delivery(), Delivery::Unknown);
    assert_eq!(U2Error::NoSession.delivery(), Delivery::NotSent);
}

/// The agent's MJPEG server (port 7810) gets one `GET /` on its own stream, by the transport id; the stream is the
/// caller's from there on (the picture's bytes come back on it as they are)
#[tokio::test]
async fn open_mjpeg_sends_one_get_to_port_7810() {
    const GET: &[u8] = b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n";
    let server = FakeAdb::start(|mut conn: FakeConn| async move {
        assert_eq!(conn.read_request().await, "host:transport-id:3");
        conn.okay().await;
        assert_eq!(conn.read_request().await, "tcp:7810");
        conn.okay().await;
        let mut get = vec![0u8; GET.len()];
        conn.stream.read_exact(&mut get).await.unwrap();
        assert_eq!(get, GET);
        conn.stream.write_all(b"HTTP/1.0 200 OK\r\n").await.unwrap();
        // nothing more was sent
        let mut rest = Vec::new();
        let _ = conn.stream.read_to_end(&mut rest).await;
        assert!(rest.is_empty(), "{rest:?}");
    })
    .await;
    assert_eq!(MJPEG_SERVICE, "tcp:7810");
    let mut stream = open_mjpeg(&server.adb(), &AdbTarget::new(SERIAL, Some(3))).await.unwrap();
    let mut head = [0u8; 17];
    stream.read_exact(&mut head).await.unwrap();
    assert_eq!(&head, b"HTTP/1.0 200 OK\r\n");
    drop(stream);
    server.finish().await;
}

/// The agent's connection (Wi-Fi) and the USB one of the same phone, as adb lists them.
const AGENT_ROUTE: &str = "host:transport-id:2";
const USB_ROUTE: &str = "host:transport-id:1";

fn agent_target() -> AdbTarget {
    AdbTarget::new("192.0.2.10:5555", Some(2))
}

fn usb_target() -> AdbTarget {
    AdbTarget::new("0A1B2C3D4E5F", Some(1))
}

/// A client of the agent on [`agent_target`] whose reads go over [`usb_target`].
fn reading_over_usb(fake: &FakeU2) -> U2Client {
    let client = in_session(fake.adb(), agent_target());
    client.set_read_target(Some(usb_target()));
    client
}

#[tokio::test]
async fn reads_go_to_the_read_target_when_set() {
    let encoded = "iVBORw0KGgoAAAANSUhEUg==";
    let fake = FakeU2::routed(move |_, _| Answer::Json(200, format!(r#"{{"value":"{encoded}"}}"#))).await;
    reading_over_usb(&fake).screenshot().await.unwrap();
    assert_eq!(fake.routes(), [USB_ROUTE]);
    fake.finish().await;
}

/// A read whose stream broke on USB (a cable pulled mid-answer) is asked once more of the agent's
/// own connection: a read changes nothing, so asking twice is safe.
#[tokio::test]
async fn a_read_whose_stream_breaks_is_retried_once_on_the_agent_target() {
    let fake = FakeU2::routed(|route, _| match route {
        USB_ROUTE => Answer::Cut,
        _ => Answer::Json(200, SOURCE.into()),
    })
    .await;
    let xml = reading_over_usb(&fake).source(Duration::from_secs(5)).await.unwrap();
    assert!(xml.contains("<hierarchy"), "{}", &xml[..200]);
    assert_eq!(fake.routes(), [USB_ROUTE, AGENT_ROUTE]);
    let paths: Vec<_> = fake.seen().into_iter().map(|s| s.path).collect();
    assert_eq!(paths, [format!("/session/{SESSION_ID}/source"), format!("/session/{SESSION_ID}/source")]);
    fake.finish().await;
}

#[tokio::test]
async fn a_read_refused_by_the_agent_is_not_retried() {
    let fake =
        FakeU2::routed(|_, _| Answer::Json(500, r#"{"value":{"error":"unknown error","message":"boom"}}"#.into()))
            .await;
    let err = reading_over_usb(&fake).source(Duration::from_secs(5)).await.unwrap_err();
    assert!(matches!(&err, U2Error::Agent { status: 500, message } if message.contains("boom")), "{err:?}");
    assert_eq!(fake.routes(), [USB_ROUTE]);
    fake.finish().await;
}

/// The health check asks `/status` of the agent's own connection (where inputs go), the tree over
/// the read target: a dead Wi-Fi link isn't called working because USB reads still answer.
#[tokio::test]
async fn the_health_check_asks_status_of_the_agent_target() {
    let fake = FakeU2::routed(|_, seen| match seen.path.as_str() {
        "/status" => Answer::Json(200, STATUS.into()),
        _ => Answer::Json(200, SOURCE.into()),
    })
    .await;
    assert!(crate::agent::alive(&reading_over_usb(&fake)).await);
    assert_eq!(fake.routes(), [AGENT_ROUTE, USB_ROUTE]);
    let paths: Vec<_> = fake.seen().into_iter().map(|s| s.path).collect();
    assert_eq!(paths, ["/status".to_owned(), format!("/session/{SESSION_ID}/source")]);
    fake.finish().await;

    // the agent's connection doesn't answer: not alive, however USB does
    let fake = FakeU2::routed(|route, seen| match (route, seen.path.as_str()) {
        (AGENT_ROUTE, _) => Answer::Cut,
        (_, "/status") => Answer::Json(200, STATUS.into()),
        _ => Answer::Json(200, SOURCE.into()),
    })
    .await;
    assert!(!crate::agent::alive(&reading_over_usb(&fake)).await);
    assert_eq!(fake.routes(), [AGENT_ROUTE], "not retried, not asked over USB");
    fake.finish().await;
}

#[tokio::test]
async fn inputs_always_go_to_the_agent_target() {
    let fake = FakeU2::routed(|_, _| ok_null()).await;
    reading_over_usb(&fake).tap(10, 20).await.unwrap();
    assert_eq!(fake.routes(), [AGENT_ROUTE]);
    assert_eq!(fake.seen()[0].path, format!("/session/{SESSION_ID}/actions"));
    fake.finish().await;
}

#[tokio::test]
async fn a_failed_input_is_never_retried() {
    let fake = FakeU2::routed(|_, _| Answer::Cut).await;
    let err = reading_over_usb(&fake).tap(10, 20).await.unwrap_err();
    assert_eq!(err.delivery(), Delivery::Sent, "{err:?}");
    assert_eq!(fake.routes(), [AGENT_ROUTE]);
    fake.finish().await;
}
