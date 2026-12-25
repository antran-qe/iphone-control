//! The client of the UiAutomator2 agent (appium-uiautomator2-server v10.6.6) on the device.
//!
//! The agent listens on the device's port 6790. Each request opens its own adb stream to that
//! port ([`Adb::open`] with `tcp:6790`) and closes it with the answer, so no host port is
//! forwarded and no connection state outlives a call.
//!
//! An input (a tap, a swipe, a key, a text, the session calls) goes to the agent's own target
//! and is never retried, here or by reconnecting: a tap that timed out may have landed, and a
//! second one would be a double tap. [`U2Error::delivery`] tells the caller what it may assume.
//!
//! A read (`/status`, the tree, a screenshot, an element's attributes, the device info) goes to
//! the read target when one is set ([`U2Client::set_read_target`]: USB while the agent runs over
//! Wi-Fi). A read whose stream failed there is asked once more of the agent's own target; a read
//! changes nothing on the device, so asking twice is safe. A read the agent itself refused is not
//! asked again. The health check's `/status` goes to the agent's own target
//! ([`U2Client::status_on_agent`]), where inputs go.

use crate::adb::{Adb, AdbError, AdbStream, AdbTarget};
use crate::http::{self, HttpError};
use base64::Engine;
use ictl_protocol::Delivery;
use serde_json::{Value, json};
use std::sync::Mutex;
use std::time::Duration;
use tokio::time::timeout_at;

/// The adb service that reaches the agent's port on the device.
const AGENT_SERVICE: &str = "tcp:6790";
/// The adb service that reaches the agent's MJPEG server: the screen, as `multipart/x-mixed-replace` JPEG parts behind
/// `--BoundaryString`, for as long as the stream stays open ([`open_mjpeg`]).
pub const MJPEG_SERVICE: &str = "tcp:7810";
/// What [`open_mjpeg`] asks of the MJPEG server: the picture, from its first byte.
const MJPEG_GET: &[u8] = b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n";
/// What [`U2Client::new_session`] sets right after the session opens: reads must not wait for
/// the UI to go idle (an animated screen never does), and other windows (keyboard, dialogs,
/// system bars) are part of the tree.
const SESSION_SETTINGS: &str = r#"{"waitForIdleTimeout":0,"waitForSelectorTimeout":0,"enableMultiWindows":true}"#;
/// How much of an answer an error message quotes.
const MAX_MESSAGE: usize = 500;
/// How long a tap holds the finger down.
const TAP_HOLD_MS: u64 = 50;
/// The pause between two taps of [`U2Client::tap_count`], finger up to finger down.
pub const MULTI_TAP_GAP_MS: u64 = 80;
/// The pause between two points of [`U2Client::tap_sequence`], finger up to finger down (the iOS
/// daemon's `SEQUENCE_GAP_MS`, `ictl-wda/src/client.rs`).
pub const SEQUENCE_GAP_MS: u64 = 40;
/// The selector that finds the element with the input focus.
const FOCUSED_SELECTOR: &str = "new UiSelector().focused(true)";
/// The W3C key under which an element reference carries its id; v10.6.6 also gives `ELEMENT`.
const ELEMENT_KEY: &str = "element-6066-11e4-a52e-4f735466cecf";

/// Why a call to the agent did not work.
#[derive(Debug, thiserror::Error)]
pub enum U2Error {
    /// The agent answered with an error status, or with something that is not its JSON.
    #[error("{}", ictl_l10n::trf!("UiAutomator2 返回 {0}：{1}", "UiAutomator2 answered {0}: {1}", .status, .message))]
    Agent { status: u16, message: String },
    #[error("UiAutomator2: {0}")]
    Transport(HttpError),
    /// A call that needs a session came before [`U2Client::new_session`]; nothing was sent.
    #[error("{}", ictl_l10n::tr!("UiAutomator2 还没有会话", "There is no UiAutomator2 session yet"))]
    NoSession,
}

impl U2Error {
    /// Whether the request may have reached the agent. An answer from the agent, even an error,
    /// says nothing certain about an input it carried, so it is [`Delivery::Unknown`].
    pub fn delivery(&self) -> Delivery {
        match self {
            U2Error::Transport(HttpError::Connect(_) | HttpError::NotSent(_)) | U2Error::NoSession => Delivery::NotSent,
            U2Error::Transport(HttpError::Sent(_)) => Delivery::Sent,
            U2Error::Agent { .. } => Delivery::Unknown,
        }
    }
}

/// The agent on one device, reached through the adb server.
///
/// Each call opens its own stream to the agent and is bounded by a timeout, from opening the
/// stream to the end of the answer, so no call waits forever.
#[derive(Debug)]
pub struct U2Client {
    adb: Adb,
    /// The device the agent runs on, by adb's transport id when adb gave one: every input goes
    /// there.
    target: AdbTarget,
    /// Where reads go when it is another connection than `target`; `None` when they go to
    /// `target`.
    read_target: Mutex<Option<AdbTarget>>,
    /// The id from [`U2Client::new_session`], used by every call under `/session/<id>`.
    session: Mutex<Option<String>>,
    timeouts: Timeouts,
}

#[derive(Debug, Clone, Copy)]
struct Timeouts {
    /// `/status`: the agent answers it without touching the UI.
    status: Duration,
    /// Opening a session: the first one after the agent starts connects to UiAutomation.
    session: Duration,
    /// Everything else, except `source`, whose timeout is the caller's. A swipe adds its length.
    call: Duration,
}

impl Default for Timeouts {
    fn default() -> Self {
        Self { status: Duration::from_secs(5), session: Duration::from_secs(30), call: Duration::from_secs(10) }
    }
}

impl U2Client {
    pub fn new(adb: Adb, target: AdbTarget) -> Self {
        Self { adb, target, read_target: Mutex::new(None), session: Mutex::new(None), timeouts: Timeouts::default() }
    }

    /// Send the reads that follow over `read` (the USB connection while the agent runs over
    /// Wi-Fi). `None`, or the agent's own target, sends them to the agent's target. Inputs always
    /// go to the agent's target.
    pub fn set_read_target(&self, read: Option<AdbTarget>) {
        *self.read_target.lock().expect("read target lock") = read.filter(|read| *read != self.target);
    }

    /// Whether the agent says it is ready. A ready agent may still fail to read the UI: this is
    /// not a liveness check on its own.
    pub async fn status(&self) -> Result<bool, U2Error> {
        ready(self.read_call("GET", "/status", None, self.timeouts.status).await?)
    }

    /// [`U2Client::status`] asked of the agent's own target, whatever the read target: what a
    /// health check needs, since inputs go there. A link to the agent that stopped carrying
    /// anything isn't hidden by reads that go elsewhere. Not retried.
    pub async fn status_on_agent(&self) -> Result<bool, U2Error> {
        ready(success(self.exchange(&self.target, "GET", "/status", None, self.timeouts.status).await?)?)
    }

    /// Open a session, keep its id for the calls that follow, and apply the session settings
    /// (no idle waits, every window in the tree). A session opened earlier is replaced. When the
    /// settings fail, the new session is kept and the error returned; neither step is retried.
    pub async fn new_session(&self) -> Result<(), U2Error> {
        let body = json!({"capabilities": {"alwaysMatch": {}, "firstMatch": [{}]}});
        let (status, answer) = self.call("POST", "/session", Some(&body), self.timeouts.session).await?;
        let id = answer["sessionId"]
            .as_str()
            .or_else(|| answer["value"]["sessionId"].as_str())
            .filter(|id| !id.is_empty())
            .ok_or_else(|| unexpected(status, "no sessionId in the new session", &answer))?;
        *self.session.lock().expect("session lock") = Some(id.to_string());
        let settings: Value = serde_json::from_str(SESSION_SETTINGS).expect("valid JSON");
        self.settings(&settings).await
    }

    /// Change the agent's settings (`waitForIdleTimeout`, `enableMultiWindows`, ...).
    pub async fn settings(&self, settings: &Value) -> Result<(), U2Error> {
        let path = self.session_path("/appium/settings")?;
        self.call("POST", &path, Some(&json!({"settings": settings})), self.timeouts.call).await?;
        Ok(())
    }

    /// The UI tree as uiautomator XML, every window included.
    pub async fn source(&self, timeout: Duration) -> Result<String, U2Error> {
        let path = self.session_path("/source")?;
        let (status, answer) = self.read_call("GET", &path, None, timeout).await?;
        match answer["value"].as_str() {
            Some(xml) => Ok(xml.to_string()),
            None => Err(unexpected(status, "no XML in /source", &answer)),
        }
    }

    /// The screen as PNG.
    pub async fn screenshot(&self) -> Result<Vec<u8>, U2Error> {
        let path = self.session_path("/screenshot")?;
        let (status, answer) = self.read_call("GET", &path, None, self.timeouts.call).await?;
        let Some(encoded) = answer["value"].as_str() else {
            return Err(unexpected(status, "no image in /screenshot", &answer));
        };
        let encoded: String = encoded.chars().filter(|c| !c.is_ascii_whitespace()).collect();
        base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .map_err(|e| U2Error::Agent { status, message: format!("screenshot is not base64: {e}") })
    }

    /// Touch down at a point in pixels and lift 50 ms later: one request, never repeated.
    pub async fn tap(&self, x_px: i32, y_px: i32) -> Result<(), U2Error> {
        self.tap_count(x_px, y_px, 1).await
    }

    /// `count` taps at one point as a single gesture (one request, never repeated): each holds
    /// 50 ms, and [`MULTI_TAP_GAP_MS`] pass between one lift and the next touch, short enough for
    /// a double tap. A count of 0 sends a gesture with no touch in it.
    pub async fn tap_count(&self, x_px: i32, y_px: i32, count: u32) -> Result<(), U2Error> {
        let mut actions = vec![json!({"type": "pointerMove", "duration": 0, "x": x_px, "y": y_px})];
        for n in 0..count {
            if n > 0 {
                actions.push(json!({"type": "pause", "duration": MULTI_TAP_GAP_MS}));
            }
            actions.push(json!({"type": "pointerDown", "button": 0}));
            actions.push(json!({"type": "pause", "duration": TAP_HOLD_MS}));
            actions.push(json!({"type": "pointerUp", "button": 0}));
        }
        let length = Duration::from_millis((TAP_HOLD_MS + MULTI_TAP_GAP_MS).saturating_mul(u64::from(count)));
        self.actions(Value::Array(actions), self.timeouts.call.saturating_add(length)).await
    }

    /// Touch down at a point in pixels, hold for `ms` milliseconds, lift: one request, never
    /// repeated.
    pub async fn long_press(&self, x_px: i32, y_px: i32, ms: u64) -> Result<(), U2Error> {
        self.actions(
            json!([
                {"type": "pointerMove", "duration": 0, "x": x_px, "y": y_px},
                {"type": "pointerDown", "button": 0},
                {"type": "pause", "duration": ms},
                {"type": "pointerUp", "button": 0},
            ]),
            self.timeouts.call.saturating_add(Duration::from_millis(ms)),
        )
        .await
    }

    /// Press a key by its Android keycode (`KEYCODE_*`): one request, never repeated.
    pub async fn press_keycode(&self, code: u32) -> Result<(), U2Error> {
        let path = self.session_path("/appium/device/press_keycode")?;
        self.call("POST", &path, Some(&json!({"keycode": code})), self.timeouts.call).await?;
        Ok(())
    }

    /// The id of the element that has the input focus; `None` when no element has it.
    pub async fn find_focused(&self) -> Result<Option<String>, U2Error> {
        let path = self.session_path("/element")?;
        let body = json!({"strategy": "-android uiautomator", "selector": FOCUSED_SELECTOR});
        let (status, answer) = self.read_exchange("POST", &path, Some(&body), self.timeouts.call).await?;
        if status == 404 && answer["value"]["error"] == "no such element" {
            return Ok(None);
        }
        if !(200..300).contains(&status) {
            return Err(agent_error(status, &answer));
        }
        let value = &answer["value"];
        match value[ELEMENT_KEY].as_str().or_else(|| value["ELEMENT"].as_str()).filter(|id| !id.is_empty()) {
            Some(id) => Ok(Some(id.to_string())),
            None => Err(unexpected(status, "no element id in the found element", &answer)),
        }
    }

    /// One attribute of an element (`className`, `password`, `hint`, ...), as the agent writes
    /// it: `"true"`/`"false"` for a flag, empty when it has no value.
    pub async fn element_attr(&self, id: &str, name: &str) -> Result<String, U2Error> {
        let path = self.element_path(id, &format!("/attribute/{name}"))?;
        let (_, answer) = self.read_call("GET", &path, None, self.timeouts.call).await?;
        Ok(match &answer["value"] {
            Value::String(text) => text.clone(),
            Value::Null => String::new(),
            other => other.to_string(),
        })
    }

    /// The text of an element. An empty field reads as its hint (v10.6.6).
    pub async fn element_text(&self, id: &str) -> Result<String, U2Error> {
        let path = self.element_path(id, "/text")?;
        let (status, answer) = self.read_call("GET", &path, None, self.timeouts.call).await?;
        match answer["value"].as_str() {
            Some(text) => Ok(text.to_string()),
            None => Err(unexpected(status, "no text in the element's text", &answer)),
        }
    }

    /// Set the text of an element: one request, never repeated. v10.6.6 replaces the field's
    /// text whatever `replace` says; adding to it is the caller's
    /// ([`crate::surface::AndroidSurface`] reads the field first).
    pub async fn set_value(&self, id: &str, text: &str, replace: bool) -> Result<(), U2Error> {
        let path = self.element_path(id, "/value")?;
        self.call("POST", &path, Some(&json!({"text": text, "replace": replace})), self.timeouts.call).await?;
        Ok(())
    }

    /// Touch down at `from_px`, move to `to_px` over `ms` milliseconds, lift: one request, never
    /// repeated.
    pub async fn swipe(&self, from_px: (i32, i32), to_px: (i32, i32), ms: u64) -> Result<(), U2Error> {
        self.actions(
            json!([
                {"type": "pointerMove", "duration": 0, "x": from_px.0, "y": from_px.1},
                {"type": "pointerDown", "button": 0},
                {"type": "pointerMove", "duration": ms, "x": to_px.0, "y": to_px.1},
                {"type": "pointerUp", "button": 0},
            ]),
            self.timeouts.call.saturating_add(Duration::from_millis(ms)),
        )
        .await
    }

    /// Touch down at `from_px`, rest there `hold_ms` milliseconds, move to `to_px` over `ms`
    /// milliseconds, lift: a drag (an icon, a row to reorder), one request, never repeated.
    pub async fn held_swipe(
        &self,
        from_px: (i32, i32),
        to_px: (i32, i32),
        hold_ms: u64,
        ms: u64,
    ) -> Result<(), U2Error> {
        self.actions(
            json!([
                {"type": "pointerMove", "duration": 0, "x": from_px.0, "y": from_px.1},
                {"type": "pointerDown", "button": 0},
                {"type": "pause", "duration": hold_ms},
                {"type": "pointerMove", "duration": ms, "x": to_px.0, "y": to_px.1},
                {"type": "pointerUp", "button": 0},
            ]),
            self.timeouts.call.saturating_add(Duration::from_millis(hold_ms.saturating_add(ms))),
        )
        .await
    }

    /// The points in px tapped one after the other as a single gesture (one request, never
    /// repeated): one finger, each tap held 50 ms, [`SEQUENCE_GAP_MS`] between one lift and the
    /// next touch. No points sends a gesture with no touch in it.
    pub async fn tap_sequence(&self, points_px: &[(i32, i32)]) -> Result<(), U2Error> {
        let mut actions = Vec::with_capacity(points_px.len() * 5);
        for (n, &(x, y)) in points_px.iter().enumerate() {
            if n > 0 {
                actions.push(json!({"type": "pause", "duration": SEQUENCE_GAP_MS}));
            }
            actions.push(json!({"type": "pointerMove", "duration": 0, "x": x, "y": y}));
            actions.push(json!({"type": "pointerDown", "button": 0}));
            actions.push(json!({"type": "pause", "duration": TAP_HOLD_MS}));
            actions.push(json!({"type": "pointerUp", "button": 0}));
        }
        let count = u64::try_from(points_px.len()).unwrap_or(u64::MAX);
        let length = Duration::from_millis((TAP_HOLD_MS + SEQUENCE_GAP_MS).saturating_mul(count));
        self.actions(Value::Array(actions), self.timeouts.call.saturating_add(length)).await
    }

    /// What the agent knows of the device (`apiVersion`, `displayDensity`, `realDisplaySize`, ...).
    pub async fn device_info(&self) -> Result<Value, U2Error> {
        let path = self.session_path("/appium/device/info")?;
        let (_, mut answer) = self.read_call("GET", &path, None, self.timeouts.call).await?;
        Ok(answer["value"].take())
    }

    /// One W3C pointer action sequence for a single touch pointer.
    async fn actions(&self, actions: Value, timeout: Duration) -> Result<(), U2Error> {
        let path = self.session_path("/actions")?;
        let body = json!({"actions": [{
            "type": "pointer",
            "id": "finger1",
            "parameters": {"pointerType": "touch"},
            "actions": actions,
        }]});
        self.call("POST", &path, Some(&body), timeout).await?;
        Ok(())
    }

    /// `/session/<id><tail>`, or [`U2Error::NoSession`] before a session is open.
    fn session_path(&self, tail: &str) -> Result<String, U2Error> {
        match self.session.lock().expect("session lock").as_deref() {
            Some(id) => Ok(format!("/session/{id}{tail}")),
            None => Err(U2Error::NoSession),
        }
    }

    /// `/session/<id>/element/<element><tail>`. An element id is the agent's (letters, digits and
    /// `-`); anything else would change the path, so it is not sent.
    fn element_path(&self, id: &str, tail: &str) -> Result<String, U2Error> {
        if id.is_empty() || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
            return Err(U2Error::Transport(HttpError::NotSent(ictl_l10n::trf!(
                "不是元素 id：{id:?}",
                "not an element id: {id:?}"
            ))));
        }
        self.session_path(&format!("/element/{id}{tail}"))
    }

    /// An input or session call: [`U2Client::exchange`] on the agent's target, where only a
    /// success status is an answer. Never retried.
    async fn call(
        &self,
        method: &str,
        path: &str,
        body: Option<&Value>,
        timeout: Duration,
    ) -> Result<(u16, Value), U2Error> {
        success(self.exchange(&self.target, method, path, body, timeout).await?)
    }

    /// A read: [`U2Client::read_exchange`], where only a success status is an answer.
    async fn read_call(
        &self,
        method: &str,
        path: &str,
        body: Option<&Value>,
        timeout: Duration,
    ) -> Result<(u16, Value), U2Error> {
        success(self.read_exchange(method, path, body, timeout).await?)
    }

    /// A read: [`U2Client::exchange`] on the read target, and when the stream failed there
    /// ([`U2Error::Transport`]), once more on the agent's target, with a timeout of its own. Any
    /// answer from the agent, an error status included, is kept as it is. Without a read target
    /// apart from the agent's, one exchange on the agent's target.
    async fn read_exchange(
        &self,
        method: &str,
        path: &str,
        body: Option<&Value>,
        timeout: Duration,
    ) -> Result<(u16, Value), U2Error> {
        let read = self.read_target.lock().expect("read target lock").clone();
        if let Some(read) = read {
            match self.exchange(&read, method, path, body, timeout).await {
                Err(U2Error::Transport(_)) => {}
                answer => return answer,
            }
        }
        self.exchange(&self.target, method, path, body, timeout).await
    }

    /// Open a stream to the agent on `target`, send one request and read the answer, all within
    /// `timeout`: its status and JSON, whatever the status. An answer that is not JSON is
    /// [`U2Error::Agent`]. Not retried here.
    async fn exchange(
        &self,
        target: &AdbTarget,
        method: &str,
        path: &str,
        body: Option<&Value>,
        timeout: Duration,
    ) -> Result<(u16, Value), U2Error> {
        let deadline = http::deadline_after(timeout);
        let stream = match timeout_at(deadline, self.adb.open(target, AGENT_SERVICE)).await {
            Ok(Ok(stream)) => stream,
            Ok(Err(e)) => return Err(U2Error::Transport(HttpError::Connect(e.to_string()))),
            Err(_) => {
                return Err(U2Error::Transport(HttpError::Connect(ictl_l10n::trf!(
                    "{0:?} 内没能打开到 {1} 的 {2} 流",
                    "no {2} stream to {1} within {0:?}",
                    timeout,
                    target.serial(),
                    AGENT_SERVICE
                ))));
            }
        };
        let (status, raw) =
            http::request_until(stream, method, path, body, deadline, timeout).await.map_err(U2Error::Transport)?;
        match serde_json::from_slice::<Value>(&raw) {
            Ok(answer) => Ok((status, answer)),
            Err(_) => Err(U2Error::Agent { status, message: clip(&String::from_utf8_lossy(&raw)) }),
        }
    }
}

/// A stream to the agent's MJPEG server on `target` ([`MJPEG_SERVICE`]), its `GET /` sent: what comes back on it is the
/// answer as the agent writes it (an HTTP/1.0 head, then a JPEG part per frame), until the stream is dropped. Not
/// bounded in time: the caller decides how long it waits for it.
pub async fn open_mjpeg(adb: &Adb, target: &AdbTarget) -> Result<AdbStream, AdbError> {
    use tokio::io::AsyncWriteExt;
    let mut stream = adb.open(target, MJPEG_SERVICE).await?;
    stream.write_all(MJPEG_GET).await?;
    stream.flush().await?;
    Ok(stream)
}

/// What `/status` says of `ready`.
fn ready((status, answer): (u16, Value)) -> Result<bool, U2Error> {
    match &answer["value"]["ready"] {
        Value::Bool(ready) => Ok(*ready),
        Value::String(ready) => Ok(ready == "true"),
        _ => Err(unexpected(status, "no `ready` in /status", &answer)),
    }
}

/// The answer when its status is a success; any other is [`U2Error::Agent`].
fn success((status, answer): (u16, Value)) -> Result<(u16, Value), U2Error> {
    if !(200..300).contains(&status) {
        return Err(agent_error(status, &answer));
    }
    Ok((status, answer))
}

/// An answer with an error status: the agent's message, else its error code, else the answer.
fn agent_error(status: u16, answer: &Value) -> U2Error {
    let value = &answer["value"];
    let message = [&value["message"], &value["error"]]
        .into_iter()
        .find_map(|m| m.as_str().filter(|m| !m.is_empty()))
        .map(clip)
        .unwrap_or_else(|| clip(&answer.to_string()));
    U2Error::Agent { status, message }
}

/// An answer with a success status that lacks what the call needs.
fn unexpected(status: u16, what: &str, answer: &Value) -> U2Error {
    U2Error::Agent { status, message: format!("{what}: {}", clip(&answer.to_string())) }
}

/// At most [`MAX_MESSAGE`] characters of `text`.
fn clip(text: &str) -> String {
    match text.char_indices().nth(MAX_MESSAGE) {
        Some((end, _)) => format!("{}...", &text[..end]),
        None => text.to_string(),
    }
}

#[cfg(test)]
pub(crate) mod tests;
