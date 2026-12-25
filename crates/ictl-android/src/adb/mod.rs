//! The adb server protocol, spoken directly over TCP.
//!
//! A request is 4 hex digits of length followed by that many bytes; the answer starts with
//! `OKAY` or `FAIL` (then 4 hex digits of length and a message). `host:` requests carry a
//! length-prefixed payload after `OKAY`. A service request (`shell,v2,raw:...`, `tcp:6790`)
//! sent after `host:transport-id:<id>` or `host:transport:<serial>` ([`AdbTarget`]) turns the
//! connection into a raw byte stream once the server answers `OKAY`: that is [`Adb::open`], which
//! later layers build shell, sync and the device agent's HTTP on.

mod devices;
mod shell;
mod sync;

pub use devices::{DeviceTracker, Endpoint, EndpointState};
pub(crate) use shell::sh_quote;
pub use shell::{OUTPUT_TAIL, ShellChild, ShellOutput};

use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::pin::Pin;
use std::task::{Context, Poll};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::TcpStream;

/// The port adb's server listens on unless `ANDROID_ADB_SERVER_PORT` says otherwise.
const DEFAULT_PORT: u16 = 5037;
const PORT_ENV: &str = "ANDROID_ADB_SERVER_PORT";
/// How long adbd gets to answer a `tcpip:` or `usb:` restart and close the stream.
const RESTART_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

/// Why an adb server request did not work.
#[derive(Debug, thiserror::Error)]
pub enum AdbError {
    /// Nothing listens on the adb server's port (the connection was refused).
    #[error("{}", ictl_l10n::tr!("adb 服务没有运行（连接被拒绝）", "The adb server is not running (connection refused)"))]
    NotRunning,
    /// The server answered `FAIL` with this message.
    #[error("adb: {0}")]
    Failed(String),
    #[error("{}", ictl_l10n::trf!("与 adb 服务通信出错：{0}", "I/O error talking to the adb server: {0}", .0))]
    Io(#[from] io::Error),
    /// The server said something the protocol does not allow.
    #[error("{}", ictl_l10n::trf!("adb 协议错误：{0}", "adb protocol error: {0}", .0))]
    Protocol(String),
}

/// The device a request goes to: by adb's transport id when adb gave one, else by its serial.
///
/// A serial can be reused: an emulator started again on the same port gets the same
/// `emulator-5554` and a new transport id. Addressed by the transport id, a request meant for the
/// device of before reaches no other device; the serial is kept to name the device in messages.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum AdbTarget {
    /// By the serial alone: an adb that lists no `transport_id:`.
    Serial(String),
    /// By the transport adb listed the device on; `serial` only names it.
    Transport { id: u64, serial: String },
}

impl AdbTarget {
    /// The target of a device adb listed with `serial` and, if it said, `transport_id`.
    pub fn new(serial: impl Into<String>, transport_id: Option<u64>) -> Self {
        let serial = serial.into();
        match transport_id {
            Some(id) => AdbTarget::Transport { id, serial },
            None => AdbTarget::Serial(serial),
        }
    }

    /// The request that switches a connection to the device: `host:transport-id:<id>` or
    /// `host:transport:<serial>`.
    pub fn service_prefix(&self) -> String {
        match self {
            AdbTarget::Serial(serial) => format!("host:transport:{serial}"),
            AdbTarget::Transport { id, .. } => format!("host:transport-id:{id}"),
        }
    }

    /// The serial, to name the device in messages: never to reach it.
    pub fn serial(&self) -> &str {
        match self {
            AdbTarget::Serial(serial) | AdbTarget::Transport { serial, .. } => serial,
        }
    }

    /// adb's refusal of a transport id it no longer has (`no device with transport id '2'`) in the
    /// words it uses for a serial, `device '<serial>' not found`; any other error as it is.
    fn not_found(&self, e: AdbError) -> AdbError {
        match (self, e) {
            (AdbTarget::Transport { serial, .. }, AdbError::Failed(m))
                if m.starts_with("no device with transport id") =>
            {
                AdbError::Failed(format!("device '{serial}' not found"))
            }
            (_, e) => e,
        }
    }
}

impl From<&str> for AdbTarget {
    fn from(serial: &str) -> Self {
        AdbTarget::Serial(serial.to_string())
    }
}

impl From<String> for AdbTarget {
    fn from(serial: String) -> Self {
        AdbTarget::Serial(serial)
    }
}

impl From<&String> for AdbTarget {
    fn from(serial: &String) -> Self {
        AdbTarget::Serial(serial.clone())
    }
}

impl From<&AdbTarget> for AdbTarget {
    fn from(target: &AdbTarget) -> Self {
        target.clone()
    }
}

impl From<&Endpoint> for AdbTarget {
    fn from(endpoint: &Endpoint) -> Self {
        AdbTarget::new(endpoint.serial.clone(), endpoint.transport_id)
    }
}

/// The adb server, reached at one address. Each request opens its own connection.
#[derive(Debug, Clone)]
pub struct Adb {
    addr: SocketAddr,
}

impl Default for Adb {
    /// `127.0.0.1:5037`, or the port in `ANDROID_ADB_SERVER_PORT`.
    fn default() -> Self {
        Self::new(adb_addr_from(std::env::var(PORT_ENV).ok().as_deref()))
    }
}

fn adb_addr_from(port_env: Option<&str>) -> SocketAddr {
    let port = port_env.and_then(|p| p.trim().parse().ok()).unwrap_or(DEFAULT_PORT);
    SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port)
}

impl Adb {
    pub fn new(addr: SocketAddr) -> Self {
        Self { addr }
    }

    /// One `host:` request with a length-prefixed answer, such as `host:version`.
    pub async fn host(&self, cmd: &str) -> Result<String, AdbError> {
        let mut stream = self.request(cmd).await?;
        let payload = read_block(&mut stream).await?;
        Ok(String::from_utf8_lossy(&payload).into_owned())
    }

    /// Switch a connection to the device `target` and start `service` on it (`shell,v2,raw:ls`,
    /// `tcp:6790`, ...). The stream returned has been answered `OKAY` for both steps and carries
    /// the service's bytes from there on.
    ///
    /// A transport id adb no longer has (the device went away, or its serial came back on another
    /// connection) is refused by the server: that is `device '<serial>' not found`, as for a serial,
    /// and nothing is sent. It is never tried again by the serial, which may be another device now.
    pub async fn open(&self, target: &AdbTarget, service: &str) -> Result<AdbStream, AdbError> {
        let mut stream = self.request(&target.service_prefix()).await.map_err(|e| target.not_found(e))?;
        send(&mut stream, service).await?;
        read_status(&mut stream).await?;
        Ok(AdbStream { inner: stream })
    }

    /// `adb connect <addr>`: have the server open a network connection to the adb daemon at `addr`
    /// (`192.0.2.10:5555`). adb answers `OKAY` even when it could not connect and says so in words,
    /// so only `connected to ...` and `already connected to ...` are success; anything else is
    /// [`AdbError::Failed`] with adb's words.
    pub async fn connect(&self, addr: &str) -> Result<(), AdbError> {
        let answer = self.host(&format!("host:connect:{addr}")).await?;
        let answer = answer.trim();
        if answer.starts_with("connected to ") || answer.starts_with("already connected to ") {
            Ok(())
        } else {
            Err(AdbError::Failed(answer.to_string()))
        }
    }

    /// `adb disconnect <addr>`. An address adb has no connection to (`no such device`) is already
    /// what was asked for, so that is `Ok`.
    pub async fn disconnect(&self, addr: &str) -> Result<(), AdbError> {
        match self.host(&format!("host:disconnect:{addr}")).await {
            Ok(_) => Ok(()),
            Err(AdbError::Failed(m)) if m.starts_with("no such device") => Ok(()),
            Err(e) => Err(e),
        }
    }

    /// `adb tcpip <port>`: restart the device's adbd listening on TCP `port` as well as USB. adbd
    /// says `restarting in TCP mode port: <port>` and closes the stream as it restarts.
    pub async fn tcpip(&self, target: impl Into<AdbTarget>, port: u16) -> Result<(), AdbError> {
        self.restart_service(target.into(), &format!("tcpip:{port}"), "restarting in TCP mode").await
    }

    /// `adb usb`: restart the device's adbd on USB only, dropping its TCP listener.
    pub async fn usb(&self, target: impl Into<AdbTarget>) -> Result<(), AdbError> {
        self.restart_service(target.into(), "usb:", "restarting in USB mode").await
    }

    /// Open `service` on `target` and read adbd's words to the end of the stream (adbd closes it
    /// as it restarts): `Ok` when they contain `expect`, else [`AdbError::Failed`] with them.
    /// Words that said `expect` before the stream broke or the wait ran out are `Ok` too: adbd
    /// said it restarts, and its restart is what cuts the stream.
    async fn restart_service(&self, target: AdbTarget, service: &str, expect: &str) -> Result<(), AdbError> {
        let mut out = Vec::new();
        let read = tokio::time::timeout(RESTART_WAIT, async {
            let mut stream = self.open(&target, service).await?;
            stream.read_to_end(&mut out).await?;
            Ok::<_, AdbError>(())
        })
        .await;
        let text = String::from_utf8_lossy(&out);
        if text.contains(expect) {
            return Ok(());
        }
        match read {
            Err(_) => Err(AdbError::Io(io::ErrorKind::TimedOut.into())),
            Ok(Err(e)) => Err(e),
            Ok(Ok(())) => Err(AdbError::Failed(text.trim().to_string())),
        }
    }

    /// Connect, send `cmd`, and read the status: what every request starts with.
    async fn request(&self, cmd: &str) -> Result<TcpStream, AdbError> {
        // Framed before connecting: a request too long to frame is our fault, not "not running".
        let frame = frame(cmd)?;
        let mut stream = TcpStream::connect(self.addr).await.map_err(|e| match e.kind() {
            io::ErrorKind::ConnectionRefused => AdbError::NotRunning,
            _ => AdbError::Io(e),
        })?;
        // Requests are small and the next thing is waiting for the answer.
        let _ = stream.set_nodelay(true);
        stream.write_all(&frame).await?;
        read_status(&mut stream).await?;
        Ok(stream)
    }
}

/// A request on the wire: 4 hex digits of length, then the text. Refuses one that does not fit.
fn frame(cmd: &str) -> Result<Vec<u8>, AdbError> {
    if cmd.len() > 0xFFFF {
        return Err(AdbError::Protocol(format!("request of {} bytes does not fit the 4-digit length", cmd.len())));
    }
    Ok(format!("{:04x}{cmd}", cmd.len()).into_bytes())
}

async fn send(stream: &mut TcpStream, cmd: &str) -> Result<(), AdbError> {
    stream.write_all(&frame(cmd)?).await?;
    Ok(())
}

/// Read `OKAY` (done) or `FAIL` plus its message (an error).
async fn read_status(stream: &mut TcpStream) -> Result<(), AdbError> {
    let mut status = [0u8; 4];
    stream.read_exact(&mut status).await?;
    match &status {
        b"OKAY" => Ok(()),
        b"FAIL" => {
            let message = read_block(stream).await?;
            Err(AdbError::Failed(String::from_utf8_lossy(&message).into_owned()))
        }
        other => Err(AdbError::Protocol(format!("expected OKAY or FAIL, got {:?}", String::from_utf8_lossy(other)))),
    }
}

/// Read one block: 4 hex digits of length, then that many bytes. Not cancel-safe (a dropped
/// future loses what it read), which is fine for a request that is abandoned with its connection;
/// a connection kept across calls uses [`take_block`] on a buffer it owns instead.
async fn read_block(stream: &mut TcpStream) -> Result<Vec<u8>, AdbError> {
    let mut len = [0u8; 4];
    stream.read_exact(&mut len).await?;
    let mut body = vec![0u8; parse_len(len)?];
    stream.read_exact(&mut body).await?;
    Ok(body)
}

/// Take one complete block off the front of `buf`, or `None` when more bytes must arrive first.
/// The buffer is left untouched in that case, so it can be filled further and tried again.
fn take_block(buf: &mut Vec<u8>) -> Result<Option<Vec<u8>>, AdbError> {
    let Some(&len) = buf.first_chunk::<4>() else {
        return Ok(None);
    };
    let len = parse_len(len)?;
    if buf.len() < 4 + len {
        return Ok(None);
    }
    let body = buf[4..4 + len].to_vec();
    buf.drain(..4 + len);
    Ok(Some(body))
}

fn parse_len(digits: [u8; 4]) -> Result<usize, AdbError> {
    // `from_str_radix` would also take a leading `+`, so check the digits themselves.
    if !digits.iter().all(u8::is_ascii_hexdigit) {
        return Err(AdbError::Protocol(format!("bad length {:?}", String::from_utf8_lossy(&digits))));
    }
    let text = std::str::from_utf8(&digits).expect("hex digits are ASCII");
    Ok(usize::from_str_radix(text, 16).expect("checked hex digits"))
}

/// The connection of [`Adb::open`] after the server said `OKAY`: raw bytes both ways.
#[derive(Debug)]
pub struct AdbStream {
    inner: TcpStream,
}

impl AsyncRead for AdbStream {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl AsyncWrite for AdbStream {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

#[cfg(test)]
pub(crate) mod tests;
