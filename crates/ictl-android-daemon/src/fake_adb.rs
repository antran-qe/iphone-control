//! A fake adb server for the daemon's tests, on a local port of its own: the tests never reach the host's adb server
//! (a real device may be connected to it).
//!
//! It answers what the daemon asks of adb while it finds devices: `host:devices-l`, `host:track-devices-l` (the
//! list again at every [`FakeAdb::set`]) and `getprop` through `host:transport-id:<id>` (or `host:transport:<serial>`)
//! and then `shell,v2,raw:getprop`, and `host:version` (`0029`). A shell command the endpoint was given an answer for
//! ([`FakeEndpoint::shell`]) prints it and exits 0. A transport id no longer listed is refused in adb's words. Any
//! other shell command fails (exit code 1, nothing printed): the agent isn't on the device. Any other service
//! (`sync:`, `tcp:`) is refused.
//! Every connection reads all the client sends before it ends (macOS turns unread bytes into a reset).

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ictl_android::adb::Adb;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::task::JoinHandle;

/// One line of the device list, and what the device answers
#[derive(Debug, Clone)]
pub(crate) struct FakeEndpoint {
    serial: String,
    state: String,
    transport: Option<u64>,
    usb: bool,
    props: Vec<(String, String)>,
    props_fail: bool,
    /// The shell commands with an answer, and what each prints
    shells: Vec<(String, String)>,
}

impl FakeEndpoint {
    /// A usable device on adb's transport `transport`
    pub(crate) fn device(serial: &str, transport: u64) -> Self {
        Self {
            serial: serial.into(),
            state: "device".into(),
            transport: Some(transport),
            usb: false,
            props: Vec::new(),
            props_fail: false,
            shells: Vec::new(),
        }
    }

    /// A device on a cable that hasn't accepted this computer's key
    pub(crate) fn unauthorized(serial: &str) -> Self {
        Self { state: "unauthorized".into(), transport: None, usb: true, ..Self::device(serial, 0) }
    }

    /// Listed on a cable (`usb:` in the list)
    pub(crate) fn on_usb(mut self) -> Self {
        self.usb = true;
        self
    }

    pub(crate) fn prop(mut self, key: &str, value: &str) -> Self {
        self.props.push((key.into(), value.into()));
        self
    }

    /// The shell command `cmd` prints `stdout` and exits 0
    pub(crate) fn shell(mut self, cmd: &str, stdout: &str) -> Self {
        self.shells.push((cmd.into(), stdout.into()));
        self
    }

    /// Listed without `transport_id:` (an older adb)
    pub(crate) fn no_transport(mut self) -> Self {
        self.transport = None;
        self
    }

    /// `getprop` fails on it
    pub(crate) fn props_fail(mut self) -> Self {
        self.props_fail = true;
        self
    }

    fn line(&self) -> String {
        let mut line = format!("{}\t{}", self.serial, self.state);
        if self.usb {
            line.push_str(" usb:1-1");
        }
        if let Some(t) = self.transport {
            line.push_str(&format!(" transport_id:{t}"));
        }
        line.push('\n');
        line
    }
}

#[derive(Default)]
struct Shared {
    endpoints: Vec<FakeEndpoint>,
    props_reads: usize,
    connections: usize,
    /// The shell commands other than `getprop`, those answered and those not, in order
    shells: Vec<String>,
    /// The requests that chose a device (`host:transport-id:<id>`, `host:transport:<serial>`), in order
    transports: Vec<String>,
}

pub(crate) struct FakeAdb {
    addr: SocketAddr,
    task: JoinHandle<()>,
    shared: Arc<Mutex<Shared>>,
    changed: watch::Sender<u64>,
    handlers: Arc<Mutex<Vec<JoinHandle<()>>>>,
}

impl FakeAdb {
    /// A server listing `endpoints`
    pub(crate) async fn start(endpoints: Vec<FakeEndpoint>) -> Self {
        Self::listen(endpoints, false).await
    }

    /// A server that accepts and reads, and never answers
    pub(crate) async fn silent() -> Self {
        Self::listen(Vec::new(), true).await
    }

    async fn listen(endpoints: Vec<FakeEndpoint>, silent: bool) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let shared = Arc::new(Mutex::new(Shared { endpoints, ..Shared::default() }));
        let changed = watch::channel(0).0;
        let handlers = Arc::new(Mutex::new(Vec::new()));
        let task = tokio::spawn({
            let (shared, changed, handlers) = (shared.clone(), changed.clone(), handlers.clone());
            async move {
                while let Ok((stream, _)) = listener.accept().await {
                    shared.lock().unwrap().connections += 1;
                    let h = if silent {
                        tokio::spawn(drain(stream))
                    } else {
                        tokio::spawn(serve(stream, shared.clone(), changed.subscribe()))
                    };
                    handlers.lock().unwrap().push(h);
                }
            }
        });
        Self { addr, task, shared, changed, handlers }
    }

    pub(crate) fn adb(&self) -> Adb {
        Adb::new(self.addr)
    }

    /// Lists `endpoints` from now on, and pushes them to whoever tracks devices
    pub(crate) fn set(&self, endpoints: Vec<FakeEndpoint>) {
        self.shared.lock().unwrap().endpoints = endpoints;
        self.changed.send_modify(|n| *n += 1);
    }

    /// How many times a device's properties were read
    pub(crate) fn props_reads(&self) -> usize {
        self.shared.lock().unwrap().props_reads
    }

    /// The shell commands run other than `getprop`, those with an answer ([`FakeEndpoint::shell`]) too, in order
    pub(crate) fn shells(&self) -> Vec<String> {
        self.shared.lock().unwrap().shells.clone()
    }

    /// The requests that chose a device (`host:transport-id:<id>`, `host:transport:<serial>`), refused ones too, in
    /// order
    pub(crate) fn transports(&self) -> Vec<String> {
        self.shared.lock().unwrap().transports.clone()
    }

    /// How many connections were made to it
    pub(crate) fn connections(&self) -> usize {
        self.shared.lock().unwrap().connections
    }

    /// Stops listening: a request from now on is refused, as when no adb server runs
    pub(crate) async fn close(&mut self) {
        if !self.task.is_finished() {
            self.task.abort();
            let _ = (&mut self.task).await;
        }
    }

    /// Waits for every connection to end, and raises the panic of one that panicked; one still open after 5 s fails
    /// the test (it waits for something the test never did)
    pub(crate) async fn finish(mut self) {
        self.close().await;
        let handles = std::mem::take(&mut *self.handlers.lock().unwrap());
        for h in handles {
            match tokio::time::timeout(Duration::from_secs(5), h).await {
                Ok(Ok(())) => {}
                Ok(Err(e)) if e.is_panic() => std::panic::resume_unwind(e.into_panic()),
                Ok(Err(e)) => panic!("fake adb connection failed: {e}"),
                Err(_) => panic!("fake adb connection still open after 5 s"),
            }
        }
    }
}

impl Drop for FakeAdb {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// One request: 4 hex digits of length, then the text; `None` when the client hung up
async fn read_request(s: &mut TcpStream) -> Option<String> {
    let mut len = [0u8; 4];
    s.read_exact(&mut len).await.ok()?;
    let len = usize::from_str_radix(std::str::from_utf8(&len).ok()?, 16).ok()?;
    let mut body = vec![0u8; len];
    s.read_exact(&mut body).await.ok()?;
    String::from_utf8(body).ok()
}

/// Reads until the client hangs up
async fn drain(mut s: TcpStream) {
    let mut buf = [0u8; 256];
    while matches!(s.read(&mut buf).await, Ok(n) if n > 0) {}
}

fn block(data: &str) -> Vec<u8> {
    format!("{:04x}{data}", data.len()).into_bytes()
}

fn packet(id: u8, data: &[u8]) -> Vec<u8> {
    let mut p = vec![id];
    p.extend_from_slice(&u32::try_from(data.len()).unwrap().to_le_bytes());
    p.extend_from_slice(data);
    p
}

fn listing(shared: &Mutex<Shared>) -> String {
    shared.lock().unwrap().endpoints.iter().map(FakeEndpoint::line).collect()
}

/// The device a `host:transport...` request chose
enum Wanted<'a> {
    Serial(&'a str),
    Transport(&'a str),
}

impl Wanted<'_> {
    fn is(&self, e: &FakeEndpoint) -> bool {
        match self {
            Wanted::Serial(serial) => e.serial == *serial,
            Wanted::Transport(id) => e.transport.is_some_and(|t| t.to_string() == *id),
        }
    }

    /// adb's words when it has no such device
    fn not_found(&self) -> String {
        match self {
            Wanted::Serial(serial) => format!("device '{serial}' not found"),
            Wanted::Transport(id) => format!("no device with transport id '{id}'"),
        }
    }
}

fn transport_of(req: &str) -> Option<Wanted<'_>> {
    if let Some(id) = req.strip_prefix("host:transport-id:") {
        return Some(Wanted::Transport(id));
    }
    req.strip_prefix("host:transport:").map(Wanted::Serial)
}

async fn serve(mut s: TcpStream, shared: Arc<Mutex<Shared>>, mut changed: watch::Receiver<u64>) {
    let Some(req) = read_request(&mut s).await else { return };
    match req.as_str() {
        "host:version" => {
            let reply = [b"OKAY".to_vec(), block("0029")].concat();
            s.write_all(&reply).await.unwrap();
        }
        "host:devices-l" => {
            let reply = [b"OKAY".to_vec(), block(&listing(&shared))].concat();
            s.write_all(&reply).await.unwrap();
        }
        "host:track-devices-l" => {
            changed.borrow_and_update();
            let first = [b"OKAY".to_vec(), block(&listing(&shared))].concat();
            s.write_all(&first).await.unwrap();
            let mut buf = [0u8; 64];
            loop {
                tokio::select! {
                    r = s.read(&mut buf) => if !matches!(r, Ok(n) if n > 0) { return },
                    c = changed.changed() => {
                        if c.is_err() {
                            return drain(s).await;
                        }
                        if s.write_all(&block(&listing(&shared))).await.is_err() {
                            return;
                        }
                    }
                }
            }
        }
        _ => match transport_of(&req) {
            Some(wanted) => {
                shared.lock().unwrap().transports.push(req.clone());
                let endpoint = shared.lock().unwrap().endpoints.iter().find(|e| wanted.is(e)).cloned();
                let Some(endpoint) = endpoint.filter(|e| e.state == "device") else {
                    let msg = wanted.not_found();
                    s.write_all(&[b"FAIL".to_vec(), block(&msg)].concat()).await.unwrap();
                    return drain(s).await;
                };
                s.write_all(b"OKAY").await.unwrap();
                let service = read_request(&mut s).await.unwrap_or_default();
                let Some(cmd) = service.strip_prefix("shell,v2,raw:") else {
                    let msg = format!("unknown service {service}");
                    s.write_all(&[b"FAIL".to_vec(), block(&msg)].concat()).await.unwrap();
                    return drain(s).await;
                };
                s.write_all(b"OKAY").await.unwrap();
                // the client closes stdin
                let mut close = [0u8; 5];
                s.read_exact(&mut close).await.unwrap();
                let out = if cmd != "getprop" {
                    shared.lock().unwrap().shells.push(cmd.to_owned());
                    match endpoint.shells.iter().find(|(c, _)| c == cmd) {
                        Some((_, stdout)) => [packet(1, stdout.as_bytes()), packet(3, &[0])].concat(),
                        // any other command (the agent's `pm path`, say) fails: nothing of it is on the device
                        None => packet(3, &[1]),
                    }
                } else if endpoint.props_fail {
                    shared.lock().unwrap().props_reads += 1;
                    [packet(2, b"getprop: no"), packet(3, &[1])].concat()
                } else {
                    shared.lock().unwrap().props_reads += 1;
                    let text: String = endpoint.props.iter().map(|(k, v)| format!("[{k}]: [{v}]\n")).collect();
                    [packet(1, text.as_bytes()), packet(3, &[0])].concat()
                };
                s.write_all(&out).await.unwrap();
            }
            None => {
                let msg = format!("unknown request {req}");
                s.write_all(&[b"FAIL".to_vec(), block(&msg)].concat()).await.unwrap();
            }
        },
    }
    drain(s).await;
}
