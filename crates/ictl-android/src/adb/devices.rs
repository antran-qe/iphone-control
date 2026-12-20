//! Listing devices and watching them come and go (`host:devices-l`, `host:track-devices-l`).

use super::{Adb, AdbError, take_block};
use tokio::io::AsyncReadExt;
use tokio::net::TcpStream;

/// One line of `devices -l`: something adb can talk to, usable or not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    pub serial: String,
    pub state: EndpointState,
    /// `transport_id:` of the line.
    pub transport_id: Option<u64>,
    /// `model:` of the line (adb writes spaces as `_`).
    pub model: Option<String>,
    /// The line has a `usb:` field: the device is on a cable, not on the network or an emulator.
    pub usb: bool,
}

/// What adb says about an endpoint's connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EndpointState {
    Device,
    Offline,
    Unauthorized,
    /// `no permissions`, with the explanation adb prints after it.
    NoPermissions(String),
    /// A state this code does not know (`recovery`, `sideload`, `bootloader`, ...), as written.
    Other(String),
}

/// Parse the text of `devices -l`, one endpoint per line; blank lines are skipped.
pub(super) fn parse_devices_l(text: &str) -> Result<Vec<Endpoint>, AdbError> {
    text.lines().filter(|l| !l.trim().is_empty()).map(parse_line).collect()
}

fn parse_line(line: &str) -> Result<Endpoint, AdbError> {
    let line = line.trim();
    let (serial, rest) = line
        .split_once(char::is_whitespace)
        .ok_or_else(|| AdbError::Protocol(format!("device line without a state: {line:?}")))?;
    let rest = rest.trim_start();

    // The state has a space in it and is followed by free text, not by `key:value` fields.
    if let Some(explanation) = rest.strip_prefix("no permissions") {
        return Ok(Endpoint {
            serial: serial.to_string(),
            state: EndpointState::NoPermissions(explanation.trim().to_string()),
            transport_id: None,
            model: None,
            usb: false,
        });
    }

    let mut fields = rest.split_whitespace();
    let state = match fields.next() {
        Some("device") => EndpointState::Device,
        Some("offline") => EndpointState::Offline,
        Some("unauthorized") => EndpointState::Unauthorized,
        Some(other) => EndpointState::Other(other.to_string()),
        None => return Err(AdbError::Protocol(format!("device line without a state: {line:?}"))),
    };
    let mut endpoint = Endpoint { serial: serial.to_string(), state, transport_id: None, model: None, usb: false };
    for field in fields {
        match field.split_once(':') {
            Some(("usb", _)) => endpoint.usb = true,
            Some(("transport_id", id)) => endpoint.transport_id = id.parse().ok(),
            Some(("model", model)) => endpoint.model = Some(model.to_string()),
            _ => {}
        }
    }
    Ok(endpoint)
}

impl Adb {
    /// Every endpoint adb knows now (`host:devices-l`).
    pub async fn devices(&self) -> Result<Vec<Endpoint>, AdbError> {
        parse_devices_l(&self.host("host:devices-l").await?)
    }

    /// Start watching (`host:track-devices-l`): the tracker yields the whole list again each time
    /// it changes, starting with the current one.
    pub async fn track_devices(&self) -> Result<DeviceTracker, AdbError> {
        let stream = self.request("host:track-devices-l").await?;
        Ok(DeviceTracker { stream, buf: Vec::new(), ended: false })
    }
}

/// The connection of [`Adb::track_devices`].
#[derive(Debug)]
pub struct DeviceTracker {
    stream: TcpStream,
    /// Bytes read and not yet returned as a list: what a cancelled [`next`](Self::next) leaves behind.
    buf: Vec<u8>,
    /// An error broke the stream: what is in `buf` would give the same error again.
    ended: bool,
}

impl DeviceTracker {
    /// The next list of endpoints, waiting for the server to push one. `None` when the server
    /// closed the connection between two lists (adb restarted); a connection cut inside a list
    /// is an error.
    ///
    /// A list that cannot be read is an error and the next one comes after it. An error in the
    /// stream itself (a bad length, a connection cut inside a list, a failed read) ends the
    /// tracker: that error once, then `None`, so a loop on `next` stops.
    ///
    /// Cancel-safe: dropping the future (a `timeout`, a `select!` against shutdown) loses nothing,
    /// because what was read of a half-arrived list stays in the tracker for the next call.
    pub async fn next(&mut self) -> Option<Result<Vec<Endpoint>, AdbError>> {
        if self.ended {
            return None;
        }
        let err = loop {
            match take_block(&mut self.buf) {
                Ok(Some(body)) => return Some(parse_devices_l(&String::from_utf8_lossy(&body))),
                Ok(None) => {}
                Err(e) => break e,
            }
            // `read_buf` is cancel-safe: it either reads into `buf` or reads nothing.
            match self.stream.read_buf(&mut self.buf).await {
                Ok(0) if self.buf.is_empty() => return None,
                Ok(0) => break AdbError::Io(std::io::ErrorKind::UnexpectedEof.into()),
                Ok(_) => {}
                Err(e) => break e.into(),
            }
        };
        self.ended = true;
        self.buf.clear();
        Some(Err(err))
    }
}
