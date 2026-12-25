//! A fake adb server for the daemon's tests, on a local port of its own: the tests never reach the host's adb server
//! (a real device may be connected to it).
//!
//! It answers what the daemon asks of adb while it finds devices: `host:devices-l`, `host:track-devices-l` (the
//! list again at every [`FakeAdb::set`]) and `getprop` through `host:transport-id:<id>` (or `host:transport:<serial>`)
//! and then `shell,v2,raw:getprop`, and `host:version` (`0029`). `getprop '<key>'` prints that property (empty when
//! it isn't set) and isn't counted among the shell commands. A shell command the endpoint was given an answer for
//! ([`FakeEndpoint::shell`]) prints it and exits 0. A transport id no longer listed is refused in adb's words. Any
//! other shell command fails (exit code 1, nothing printed): the agent isn't on the device.
//! `host:connect:<addr>` is answered from a script ([`FakeAdb::on_connect`]): the endpoint scripted is listed from
//! then on (and pushed to whoever tracks devices), a scripted failure is adb's words, an address with no script
//! is refused. `host:disconnect:<addr>` stops listing that address (`no such device` when it wasn't). Both are
//! recorded ([`FakeAdb::hosts`]). The device services `tcpip:<port>` and `usb:` answer as adbd does
//! (`restarting in TCP mode port: <port>`, `restarting in USB mode`) and close, or are refused where the endpoint
//! says so ([`FakeEndpoint::refuses`]); they are recorded either way ([`FakeAdb::services`]), and the listing doesn't
//! change, unless the endpoint cuts that service ([`FakeEndpoint::cut`]). Any other service (`sync:`, `tcp:`) is
//! refused.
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
    /// The restart services (`tcpip:<port>`, `usb:`) adbd refuses here
    refused: Vec<String>,
    /// A restart service whose stream is cut before adbd says it restarts, and what the endpoint is after it
    /// ([`FakeEndpoint::cut`])
    cut: Option<(String, Option<Box<FakeEndpoint>>)>,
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
            refused: Vec::new(),
            cut: None,
        }
    }

    /// A device on a cable that hasn't accepted this computer's key
    pub(crate) fn unauthorized(serial: &str) -> Self {
        Self { state: "unauthorized".into(), transport: None, usb: true, ..Self::device(serial, 0) }
    }

    /// A connection adb keeps but can't use now (a network address whose phone doesn't answer)
    pub(crate) fn offline(serial: &str) -> Self {
        Self { state: "offline".into(), transport: None, ..Self::device(serial, 0) }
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

    /// adbd refuses the restart service `service` (`usb:`, `tcpip:5555`): it is still recorded
    pub(crate) fn refuses(mut self, service: &str) -> Self {
        self.refused.push(service.into());
        self
    }

    /// adbd restarts on the restart service `service` but its stream ends before it says so (cut as adbd restarted):
    /// still recorded, and the endpoint is `then` from there on (no longer listed when `None`)
    pub(crate) fn cut(mut self, service: &str, then: Option<FakeEndpoint>) -> Self {
        self.cut = Some((service.into(), then.map(Box::new)));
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
    /// What `host:connect:<addr>` gives, by address ([`FakeAdb::on_connect`])
    connects: Vec<(String, Result<FakeEndpoint, String>)>,
    /// The `host:connect:` and `host:disconnect:` requests, in order
    hosts: Vec<String>,
    /// The device services other than a shell opened (`tcpip:5555`, `usb:`), in order
    services: Vec<String>,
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
                        tokio::spawn(serve(stream, shared.clone(), changed.subscribe(), changed.clone()))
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

    /// `host:connect:<addr>` from now on: `Ok`, `endpoint` is listed (and pushed to whoever tracks devices) and adb
    /// says `connected to <addr>`; `Err`, adb says those words and nothing is listed
    pub(crate) fn on_connect(&self, addr: &str, result: Result<FakeEndpoint, String>) {
        let mut shared = self.shared.lock().unwrap();
        shared.connects.retain(|(a, _)| a != addr);
        shared.connects.push((addr.into(), result));
    }

    /// The `host:connect:<addr>` and `host:disconnect:<addr>` requests, in order
    pub(crate) fn hosts(&self) -> Vec<String> {
        self.shared.lock().unwrap().hosts.clone()
    }

    /// The device services opened other than a shell (`tcpip:5555`, `usb:`), in order
    pub(crate) fn services(&self) -> Vec<String> {
        self.shared.lock().unwrap().services.clone()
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

/// `host:connect:<addr>`: what adb answers, the endpoint scripted listed and pushed
fn connect(shared: &Mutex<Shared>, changed: &watch::Sender<u64>, addr: &str) -> String {
    let mut shared = shared.lock().unwrap();
    shared.hosts.push(format!("host:connect:{addr}"));
    let scripted = shared.connects.iter().find(|(a, _)| a == addr).map(|(_, r)| r.clone());
    match scripted {
        Some(Ok(endpoint)) => {
            if shared.endpoints.iter().any(|e| e.serial == addr) {
                return format!("already connected to {addr}");
            }
            shared.endpoints.push(endpoint);
            drop(shared);
            changed.send_modify(|n| *n += 1);
            format!("connected to {addr}")
        }
        Some(Err(words)) => words,
        None => format!("failed to connect to '{addr}': Connection refused"),
    }
}

/// `host:disconnect:<addr>`: `Ok` with adb's words when it was listed (no longer), else `Err` with them
fn disconnect(shared: &Mutex<Shared>, changed: &watch::Sender<u64>, addr: &str) -> Result<String, String> {
    let mut shared = shared.lock().unwrap();
    shared.hosts.push(format!("host:disconnect:{addr}"));
    let before = shared.endpoints.len();
    shared.endpoints.retain(|e| e.serial != addr);
    if shared.endpoints.len() == before {
        return Err(format!("no such device '{addr}'"));
    }
    drop(shared);
    changed.send_modify(|n| *n += 1);
    Ok(format!("disconnected {addr}"))
}

/// What adbd says to a restart service (`tcpip:<port>`, `usb:`); `None` for any other service
fn restart_words(service: &str) -> Option<String> {
    if service == "usb:" {
        return Some("restarting in USB mode\n".into());
    }
    let port = service.strip_prefix("tcpip:")?;
    Some(format!("restarting in TCP mode port: {port}\n"))
}

/// `getprop '<key>'`: the key
fn single_prop(cmd: &str) -> Option<&str> {
    cmd.strip_prefix("getprop '")?.strip_suffix('\'')
}

async fn serve(
    mut s: TcpStream,
    shared: Arc<Mutex<Shared>>,
    mut changed: watch::Receiver<u64>,
    notify: watch::Sender<u64>,
) {
    let Some(req) = read_request(&mut s).await else { return };
    if let Some(addr) = req.strip_prefix("host:connect:") {
        let words = connect(&shared, &notify, addr);
        s.write_all(&[b"OKAY".to_vec(), block(&words)].concat()).await.unwrap();
        return drain(s).await;
    }
    if let Some(addr) = req.strip_prefix("host:disconnect:") {
        let reply = match disconnect(&shared, &notify, addr) {
            Ok(words) => [b"OKAY".to_vec(), block(&words)].concat(),
            Err(words) => [b"FAIL".to_vec(), block(&words)].concat(),
        };
        s.write_all(&reply).await.unwrap();
        return drain(s).await;
    }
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
            // the server going away is what ends a tracker: it holds no sender of its own
            drop(notify);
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
                if let Some(words) = restart_words(&service) {
                    shared.lock().unwrap().services.push(service.clone());
                    if endpoint.refused.contains(&service) {
                        s.write_all(&[b"FAIL".to_vec(), block("closed")].concat()).await.unwrap();
                        return drain(s).await;
                    }
                    if let Some((_, then)) = endpoint.cut.as_ref().filter(|(cut, _)| *cut == service) {
                        {
                            let mut shared = shared.lock().unwrap();
                            let at = shared.endpoints.iter().position(|e| wanted.is(e));
                            match (at, then) {
                                (Some(i), Some(then)) => shared.endpoints[i] = (**then).clone(),
                                (Some(i), None) => {
                                    shared.endpoints.remove(i);
                                }
                                (None, _) => {}
                            }
                        }
                        notify.send_modify(|n| *n += 1);
                        s.write_all(b"OKAY").await.unwrap();
                        let _ = s.shutdown().await;
                        return drain(s).await;
                    }
                    s.write_all(&[b"OKAY".to_vec(), words.into_bytes()].concat()).await.unwrap();
                    // adbd closes the stream as it restarts
                    let _ = s.shutdown().await;
                    return drain(s).await;
                }
                let Some(cmd) = service.strip_prefix("shell,v2,raw:") else {
                    let msg = format!("unknown service {service}");
                    s.write_all(&[b"FAIL".to_vec(), block(&msg)].concat()).await.unwrap();
                    return drain(s).await;
                };
                s.write_all(b"OKAY").await.unwrap();
                // the client closes stdin
                let mut close = [0u8; 5];
                s.read_exact(&mut close).await.unwrap();
                let out = if let Some(key) = single_prop(cmd) {
                    if endpoint.props_fail {
                        [packet(2, b"getprop: no"), packet(3, &[1])].concat()
                    } else {
                        let value = endpoint.props.iter().find(|(k, _)| k == key).map_or("", |(_, v)| v.as_str());
                        [packet(1, format!("{value}\n").as_bytes()), packet(3, &[0])].concat()
                    }
                } else if cmd != "getprop" {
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
