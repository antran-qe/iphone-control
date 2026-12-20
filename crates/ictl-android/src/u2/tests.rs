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

/// What the fake agent does with a request: answer with a status and a body, or say nothing.
pub(crate) enum Answer {
    Json(u16, String),
    Silent,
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
    }
}

/// A client of the agent on `serial` through `adb` that already holds the session of
/// `session.json`.
pub(crate) fn in_session(adb: Adb, serial: &str) -> U2Client {
    let client = U2Client::new(adb, serial.into());
    *client.session.lock().unwrap() = Some(SESSION_ID.into());
    client
}

/// A fake adb server whose every connection asks for `tcp:6790` on [`SERIAL`] and then carries
/// one HTTP request, answered by `answer`. Every request is recorded, answered or not.
pub(crate) struct FakeU2 {
    server: FakeAdb,
    seen: Arc<Mutex<Vec<Seen>>>,
}

impl FakeU2 {
    pub(crate) async fn start(answer: impl Fn(&Seen) -> Answer + Send + Sync + 'static) -> Self {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let answer = Arc::new(answer);
        let server = FakeAdb::start({
            let seen = seen.clone();
            move |mut conn: FakeConn| {
                let (seen, answer) = (seen.clone(), answer.clone());
                async move {
                    assert_eq!(conn.read_request().await, format!("host:transport:{SERIAL}"));
                    conn.okay().await;
                    assert_eq!(conn.read_request().await, "tcp:6790");
                    conn.okay().await;
                    let request = read_http(&mut conn.stream).await;
                    seen.lock().unwrap().push(request.clone());
                    respond(&mut conn.stream, answer(&request)).await;
                }
            }
        })
        .await;
        Self { server, seen }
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

#[test]
fn delivery_follows_the_error() {
    let sent = U2Error::Transport(HttpError::Sent("timed out".into()));
    assert_eq!(sent.delivery(), Delivery::Sent);
    assert_eq!(U2Error::Transport(HttpError::NotSent("x".into())).delivery(), Delivery::NotSent);
    assert_eq!(U2Error::Transport(HttpError::Connect("x".into())).delivery(), Delivery::NotSent);
    assert_eq!(U2Error::Agent { status: 500, message: "x".into() }.delivery(), Delivery::Unknown);
    assert_eq!(U2Error::NoSession.delivery(), Delivery::NotSent);
}
