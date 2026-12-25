//! A fake adb server and the protocol tests.
//!
//! [`FakeAdb`] is reusable: later modules (shell, sync, the device agent) start it with a handler
//! that plays the server side of one connection, and point an [`Adb`] at it.

use super::*;
use std::future::Future;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Notify, mpsc};

/// The server side of one accepted connection.
pub(crate) struct FakeConn {
    /// The raw socket, for what the helpers below do not cover (stream payloads, closing early).
    pub(crate) stream: TcpStream,
}

impl FakeConn {
    /// Read one request: 4 hex digits of length, then that many bytes.
    pub(crate) async fn read_request(&mut self) -> String {
        let mut len = [0u8; 4];
        self.stream.read_exact(&mut len).await.expect("request length");
        let len = usize::from_str_radix(std::str::from_utf8(&len).unwrap(), 16).unwrap();
        let mut body = vec![0u8; len];
        self.stream.read_exact(&mut body).await.expect("request body");
        String::from_utf8(body).unwrap()
    }

    /// `OKAY` with nothing after it: the request is accepted.
    pub(crate) async fn okay(&mut self) {
        self.stream.write_all(b"OKAY").await.unwrap();
    }

    /// `FAIL`, the length, and the message.
    pub(crate) async fn fail(&mut self, message: &str) {
        self.stream.write_all(format!("FAIL{:04x}{message}", message.len()).as_bytes()).await.unwrap();
    }

    /// One length-prefixed block of data (no status): what a `host:` answer carries, and what
    /// `track-devices` pushes.
    pub(crate) async fn block(&mut self, data: &str) {
        self.stream.write_all(format!("{:04x}{data}", data.len()).as_bytes()).await.unwrap();
    }

    /// `OKAY` and then one block: the answer to a `host:` request.
    pub(crate) async fn reply(&mut self, data: &str) {
        self.okay().await;
        self.block(data).await;
    }
}

/// A listener on `127.0.0.1:0` that runs `handler` for every connection it accepts.
///
/// A handler that panics (a failed `assert_eq!` on a request, say) only ends its own task, so a
/// test that cares calls [`FakeAdb::finish`] at its end to turn that panic into a test failure.
pub(crate) struct FakeAdb {
    addr: SocketAddr,
    task: tokio::task::JoinHandle<()>,
    handlers: Arc<Mutex<Vec<tokio::task::JoinHandle<()>>>>,
}

impl FakeAdb {
    pub(crate) async fn start<F, Fut>(handler: F) -> Self
    where
        F: Fn(FakeConn) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handlers = Arc::new(Mutex::new(Vec::new()));
        let task = tokio::spawn({
            let handlers = handlers.clone();
            async move {
                while let Ok((stream, _)) = listener.accept().await {
                    let handle = tokio::spawn(handler(FakeConn { stream }));
                    handlers.lock().unwrap().push(handle);
                }
            }
        });
        Self { addr, task, handlers }
    }

    pub(crate) fn adb(&self) -> Adb {
        Adb::new(self.addr)
    }

    /// Wait for every handler to end and re-raise the panic of one that panicked. A handler that
    /// does not end within 5 seconds fails the test too: it is waiting for something the test
    /// never did.
    pub(crate) async fn finish(self) {
        self.task.abort();
        let handles = std::mem::take(&mut *self.handlers.lock().unwrap());
        for handle in handles {
            match tokio::time::timeout(Duration::from_secs(5), handle).await {
                Ok(Ok(())) => {}
                Ok(Err(e)) if e.is_panic() => std::panic::resume_unwind(e.into_panic()),
                Ok(Err(e)) => panic!("fake adb handler failed: {e}"),
                Err(_) => panic!("fake adb handler did not finish within 5 s"),
            }
        }
    }
}

impl Drop for FakeAdb {
    fn drop(&mut self) {
        self.task.abort();
    }
}

const DEVICES_L: &str = include_str!("../../tests/fixtures/adb/devices-l.txt");

#[tokio::test]
async fn host_returns_payload() {
    let server = FakeAdb::start(|mut conn| async move {
        assert_eq!(conn.read_request().await, "host:version");
        conn.reply("0029").await;
    })
    .await;
    assert_eq!(server.adb().host("host:version").await.unwrap(), "0029");
    server.finish().await;
}

#[tokio::test]
async fn fail_is_reported_with_message() {
    let server = FakeAdb::start(|mut conn| async move {
        conn.read_request().await;
        conn.fail("device 'x' not found").await;
    })
    .await;
    let err = server.adb().host("host:transport:x").await.unwrap_err();
    assert!(matches!(&err, AdbError::Failed(m) if m == "device 'x' not found"), "{err:?}");
    server.finish().await;
}

#[tokio::test]
async fn refused_connection_is_not_running() {
    // Bind to learn a free port, then close it so nothing listens there.
    let port = {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        listener.local_addr().unwrap()
    };
    let err = Adb::new(port).host("host:version").await.unwrap_err();
    assert!(matches!(err, AdbError::NotRunning), "{err:?}");
}

#[tokio::test]
async fn server_that_closes_mid_answer_is_an_io_error() {
    let server = FakeAdb::start(|mut conn| async move {
        conn.read_request().await;
        conn.okay().await;
        // Promises 16 bytes, sends 2, then hangs up.
        conn.stream.write_all(b"0010ab").await.unwrap();
    })
    .await;
    let err = server.adb().host("host:version").await.unwrap_err();
    assert!(matches!(err, AdbError::Io(_)), "{err:?}");
    server.finish().await;
}

#[tokio::test]
async fn garbage_status_is_a_protocol_error() {
    let server = FakeAdb::start(|mut conn| async move {
        conn.read_request().await;
        conn.stream.write_all(b"WHAT").await.unwrap();
    })
    .await;
    let err = server.adb().host("host:version").await.unwrap_err();
    assert!(matches!(err, AdbError::Protocol(_)), "{err:?}");
    server.finish().await;
}

#[tokio::test]
async fn oversized_request_is_refused_before_connecting() {
    let big = "x".repeat(0x1_0000);
    // Nothing listens on this address: the error must not be NotRunning.
    let addr: SocketAddr = "127.0.0.1:9".parse().unwrap();
    let err = Adb::new(addr).host(&big).await.unwrap_err();
    assert!(matches!(err, AdbError::Protocol(_)), "{err:?}");
}

#[test]
fn default_port_follows_the_environment_variable() {
    assert_eq!(adb_addr_from(None).port(), 5037);
    assert_eq!(adb_addr_from(Some("5038")).port(), 5038);
    assert_eq!(adb_addr_from(Some("not a port")).port(), 5037);
    assert!(adb_addr_from(None).ip().is_loopback());
}

#[test]
fn devices_l_parses_every_state() {
    let endpoints = devices::parse_devices_l(DEVICES_L).unwrap();
    assert_eq!(endpoints.len(), 6);

    let usb = &endpoints[0];
    assert_eq!(usb.serial, "R5CT90ABCDE");
    assert_eq!(usb.state, EndpointState::Device);
    assert_eq!(usb.transport_id, Some(1));
    assert_eq!(usb.model.as_deref(), Some("Pixel_7"));
    assert!(usb.usb);

    let wifi = &endpoints[1];
    assert_eq!(wifi.serial, "192.0.2.10:5555");
    assert_eq!(wifi.state, EndpointState::Device);
    assert_eq!(wifi.transport_id, Some(2));

    let emulator = &endpoints[2];
    assert_eq!(emulator.serial, "emulator-5554");
    assert_eq!(emulator.state, EndpointState::Device);
    assert_eq!(emulator.model.as_deref(), Some("sdk_gphone64_arm64"));

    assert_eq!(endpoints[3].serial, "XYZ");
    assert_eq!(endpoints[3].state, EndpointState::Unauthorized);
    assert_eq!(endpoints[4].serial, "ABC");
    assert_eq!(endpoints[4].state, EndpointState::Offline);
    assert_eq!(endpoints[5].serial, "DEF");
    assert_eq!(
        endpoints[5].state,
        EndpointState::NoPermissions(
            "(missing udev rules? user is in the plugdev group); see [http://developer.android.com/tools/device.html]"
                .into()
        )
    );

    let usb_flags: Vec<bool> = endpoints.iter().map(|e| e.usb).collect();
    assert_eq!(usb_flags, [true, false, false, false, false, false]);
}

#[test]
fn unknown_state_is_kept_and_blank_lines_are_skipped() {
    let endpoints = devices::parse_devices_l("\nQ1  recovery transport_id:9\n\n").unwrap();
    assert_eq!(endpoints.len(), 1);
    assert_eq!(endpoints[0].state, EndpointState::Other("recovery".into()));
    assert_eq!(endpoints[0].transport_id, Some(9));
    assert_eq!(devices::parse_devices_l("").unwrap(), []);
}

#[test]
fn line_without_a_state_is_a_protocol_error() {
    let err = devices::parse_devices_l("lonely\n").unwrap_err();
    assert!(matches!(err, AdbError::Protocol(_)), "{err:?}");
}

#[tokio::test]
async fn devices_asks_for_devices_l() {
    let server = FakeAdb::start(|mut conn| async move {
        assert_eq!(conn.read_request().await, "host:devices-l");
        conn.reply(DEVICES_L).await;
    })
    .await;
    assert_eq!(server.adb().devices().await.unwrap().len(), 6);
    server.finish().await;
}

#[tokio::test]
async fn open_switches_transport_then_service() {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let server = FakeAdb::start(move |mut conn| {
        let tx = tx.clone();
        async move {
            for _ in 0..2 {
                let request = conn.read_request().await;
                tx.send(request).unwrap();
                conn.okay().await;
            }
            conn.stream.write_all(b"hi\n").await.unwrap();
            let mut echoed = [0u8; 4];
            conn.stream.read_exact(&mut echoed).await.unwrap();
            conn.stream.write_all(&echoed).await.unwrap();
        }
    })
    .await;

    let mut stream = server.adb().open(&"S1".into(), "shell,v2,raw:echo hi").await.unwrap();
    assert_eq!(rx.recv().await.unwrap(), "host:transport:S1");
    assert_eq!(rx.recv().await.unwrap(), "shell,v2,raw:echo hi");

    // After OKAY the connection is a raw byte stream, both ways.
    let mut hi = [0u8; 3];
    stream.read_exact(&mut hi).await.unwrap();
    assert_eq!(&hi, b"hi\n");
    stream.write_all(b"ping").await.unwrap();
    let mut pong = [0u8; 4];
    stream.read_exact(&mut pong).await.unwrap();
    assert_eq!(&pong, b"ping");
    server.finish().await;
}

#[tokio::test]
async fn open_reports_a_failed_transport_switch() {
    let server = FakeAdb::start(|mut conn| async move {
        conn.read_request().await;
        conn.fail("device 'S1' not found").await;
    })
    .await;
    let err = server.adb().open(&"S1".into(), "shell:true").await.err().unwrap();
    assert!(matches!(&err, AdbError::Failed(m) if m == "device 'S1' not found"), "{err:?}");
    server.finish().await;
}

#[tokio::test]
async fn open_by_transport_id_sends_host_transport_id() {
    let server = FakeAdb::start(|mut conn| async move {
        assert_eq!(conn.read_request().await, "host:transport-id:2");
        conn.okay().await;
        assert_eq!(conn.read_request().await, "shell:true");
        conn.okay().await;
    })
    .await;
    let target = AdbTarget::new("emulator-5554", Some(2));
    assert_eq!(target, AdbTarget::Transport { id: 2, serial: "emulator-5554".into() });
    assert_eq!(target.service_prefix(), "host:transport-id:2");
    // the serial names the device in messages, it is never what reaches it
    assert_eq!(target.serial(), "emulator-5554");
    server.adb().open(&target, "shell:true").await.unwrap();
    server.finish().await;
}

#[tokio::test]
async fn open_without_a_transport_id_uses_the_serial() {
    let server = FakeAdb::start(|mut conn| async move {
        assert_eq!(conn.read_request().await, "host:transport:emulator-5554");
        conn.okay().await;
        assert_eq!(conn.read_request().await, "shell:true");
        conn.okay().await;
    })
    .await;
    let target = AdbTarget::new("emulator-5554", None);
    assert_eq!(target, AdbTarget::from("emulator-5554"));
    assert_eq!(target.service_prefix(), "host:transport:emulator-5554");
    assert_eq!(target.serial(), "emulator-5554");
    server.adb().open(&target, "shell:true").await.unwrap();
    server.finish().await;
}

/// An endpoint adb listed with a transport id is reached by it; one listed without (an older adb) by its serial.
#[test]
fn an_endpoint_is_reached_by_its_transport_id_when_adb_gives_one() {
    let endpoint = |transport_id| Endpoint {
        serial: "emulator-5554".into(),
        state: EndpointState::Device,
        transport_id,
        model: None,
        usb: false,
    };
    assert_eq!(AdbTarget::from(&endpoint(Some(7))), AdbTarget::Transport { id: 7, serial: "emulator-5554".into() });
    assert_eq!(AdbTarget::from(&endpoint(None)), AdbTarget::Serial("emulator-5554".into()));
}

/// adb refuses a transport id it no longer has in words of its own; the error says it as for a serial, and no
/// service is asked for. Any other refusal (offline, unauthorized) is passed on as it is.
#[tokio::test]
async fn a_gone_transport_id_is_device_not_found() {
    let server = FakeAdb::start(|mut conn| async move {
        match conn.read_request().await.as_str() {
            "host:transport-id:2" => conn.fail("no device with transport id '2'").await,
            "host:transport-id:3" => conn.fail("device offline").await,
            other => panic!("unexpected {other}"),
        }
    })
    .await;
    let gone = AdbTarget::Transport { id: 2, serial: "emulator-5554".into() };
    let err = server.adb().open(&gone, "shell:true").await.err().unwrap();
    assert!(matches!(&err, AdbError::Failed(m) if m == "device 'emulator-5554' not found"), "{err:?}");
    let offline = AdbTarget::Transport { id: 3, serial: "emulator-5554".into() };
    let err = server.adb().open(&offline, "shell:true").await.err().unwrap();
    assert!(matches!(&err, AdbError::Failed(m) if m == "device offline"), "{err:?}");
    server.finish().await;
}

#[tokio::test]
async fn open_reports_a_failed_service() {
    let server = FakeAdb::start(|mut conn| async move {
        conn.read_request().await;
        conn.okay().await;
        conn.read_request().await;
        conn.fail("closed").await;
    })
    .await;
    let err = server.adb().open(&"S1".into(), "tcp:6790").await.err().unwrap();
    assert!(matches!(&err, AdbError::Failed(m) if m == "closed"), "{err:?}");
    server.finish().await;
}

#[tokio::test]
async fn track_devices_yields_each_update() {
    let server = FakeAdb::start(|mut conn| async move {
        assert_eq!(conn.read_request().await, "host:track-devices-l");
        conn.okay().await;
        conn.block("S1  device usb:1-1 transport_id:1\n").await;
        conn.block("S1  device usb:1-1 transport_id:1\nS2  offline transport_id:2\n").await;
        // Dropping the connection here is the server closing.
    })
    .await;

    let mut tracker = server.adb().track_devices().await.unwrap();
    let first = tracker.next().await.unwrap().unwrap();
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].serial, "S1");
    let second = tracker.next().await.unwrap().unwrap();
    assert_eq!(second.len(), 2);
    assert_eq!(second[1].state, EndpointState::Offline);
    assert!(tracker.next().await.is_none());
    server.finish().await;
}

#[tokio::test]
async fn track_devices_reports_an_empty_list() {
    let server = FakeAdb::start(|mut conn| async move {
        conn.read_request().await;
        conn.okay().await;
        conn.block("").await;
    })
    .await;
    let mut tracker = server.adb().track_devices().await.unwrap();
    assert_eq!(tracker.next().await.unwrap().unwrap(), []);
    assert!(tracker.next().await.is_none());
    server.finish().await;
}

#[tokio::test]
async fn track_devices_cut_off_mid_block_is_an_error() {
    let server = FakeAdb::start(|mut conn| async move {
        conn.read_request().await;
        conn.okay().await;
        conn.stream.write_all(b"0020S1  dev").await.unwrap();
    })
    .await;
    let mut tracker = server.adb().track_devices().await.unwrap();
    let err = tracker.next().await.unwrap().unwrap_err();
    assert!(matches!(err, AdbError::Io(_)), "{err:?}");
    assert_tracker_ended(&mut tracker).await;
    server.finish().await;
}

/// After an error the tracker is over: a loop on `next` ends instead of getting the same error
/// again and again.
async fn assert_tracker_ended(tracker: &mut DeviceTracker) {
    for _ in 0..3 {
        let next = tokio::time::timeout(Duration::from_millis(300), tracker.next()).await;
        assert!(matches!(next, Ok(None)), "{next:?}");
    }
}

/// Later layers box the stream or move it into tasks: it must stay a plain async byte stream.
#[test]
fn adb_stream_is_an_async_byte_stream() {
    fn assert_stream<T: AsyncRead + AsyncWrite + Unpin + Send>() {}
    assert_stream::<AdbStream>();
}

#[test]
fn length_digits_must_be_hex() {
    assert_eq!(parse_len(*b"0000").unwrap(), 0);
    assert_eq!(parse_len(*b"00ff").unwrap(), 255);
    assert_eq!(parse_len(*b"FFFF").unwrap(), 0xFFFF);
    for bad in [*b"zzzz", *b"+0ff", *b"-001", *b"00 1", *b"0x01", *b"\0\0\0\0"] {
        let err = parse_len(bad).unwrap_err();
        assert!(matches!(err, AdbError::Protocol(_)), "{bad:?}: {err:?}");
    }
}

#[tokio::test]
async fn track_devices_bad_length_is_a_protocol_error() {
    let server = FakeAdb::start(|mut conn| async move {
        conn.read_request().await;
        conn.okay().await;
        conn.stream.write_all(b"+002S1").await.unwrap();
    })
    .await;
    let mut tracker = server.adb().track_devices().await.unwrap();
    let err = tracker.next().await.unwrap().unwrap_err();
    assert!(matches!(err, AdbError::Protocol(_)), "{err:?}");
    assert_tracker_ended(&mut tracker).await;
    server.finish().await;
}

/// A server that sends each of `chunks` when the test says so (`go` is notified once per chunk).
async fn tracker_fed_by_steps(chunks: Vec<Vec<u8>>) -> (FakeAdb, Arc<Notify>) {
    let go = Arc::new(Notify::new());
    let server = FakeAdb::start({
        let go = go.clone();
        move |mut conn| {
            let go = go.clone();
            let chunks = chunks.clone();
            async move {
                conn.read_request().await;
                conn.okay().await;
                for chunk in chunks {
                    go.notified().await;
                    conn.stream.write_all(&chunk).await.unwrap();
                    conn.stream.flush().await.unwrap();
                }
            }
        }
    })
    .await;
    (server, go)
}

#[tokio::test]
async fn track_devices_next_survives_being_cancelled_mid_frame() {
    let body = "S1  device usb:1-1 transport_id:1\nS2  offline transport_id:2\n";
    let frame = format!("{:04x}{body}", body.len()).into_bytes();
    // Cut inside the length digits, inside the body, and the rest.
    let chunks = vec![frame[..2].to_vec(), frame[2..10].to_vec(), frame[10..].to_vec()];
    let (server, go) = tracker_fed_by_steps(chunks).await;
    let mut tracker = server.adb().track_devices().await.unwrap();

    for _ in 0..2 {
        go.notify_one();
        // The timeout fires with part of the list read; dropping `next()` must not lose it.
        let cancelled = tokio::time::timeout(Duration::from_millis(100), tracker.next()).await;
        assert!(cancelled.is_err(), "the list is not complete yet");
    }
    go.notify_one();
    let list = tracker.next().await.unwrap().unwrap();
    assert_eq!(list.len(), 2);
    assert_eq!(list[0].serial, "S1");
    assert_eq!(list[1].state, EndpointState::Offline);
    server.finish().await;
}

#[tokio::test]
async fn track_devices_reassembles_a_frame_split_across_writes() {
    let first = "S1  device transport_id:1\n";
    let second = "S1  device transport_id:1\nS2  unauthorized transport_id:2\n";
    let wire = format!("{:04x}{first}{:04x}{second}", first.len(), second.len()).into_bytes();
    let server = FakeAdb::start(move |mut conn| {
        let wire = wire.clone();
        async move {
            conn.read_request().await;
            conn.okay().await;
            conn.stream.set_nodelay(true).unwrap();
            // Three bytes at a time, so every length and every body is split.
            for piece in wire.chunks(3) {
                conn.stream.write_all(piece).await.unwrap();
                conn.stream.flush().await.unwrap();
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        }
    })
    .await;
    let mut tracker = server.adb().track_devices().await.unwrap();
    assert_eq!(tracker.next().await.unwrap().unwrap().len(), 1);
    assert_eq!(tracker.next().await.unwrap().unwrap().len(), 2);
    assert!(tracker.next().await.is_none());
    server.finish().await;
}

#[tokio::test]
async fn track_devices_returns_lists_that_arrive_in_one_write() {
    let server = FakeAdb::start(|mut conn| async move {
        conn.read_request().await;
        conn.okay().await;
        let (a, b) = ("S1  device\n", "S1  device\nS2  device\n");
        let wire = format!("{:04x}{a}{:04x}{b}", a.len(), b.len());
        conn.stream.write_all(wire.as_bytes()).await.unwrap();
    })
    .await;
    let mut tracker = server.adb().track_devices().await.unwrap();
    assert_eq!(tracker.next().await.unwrap().unwrap().len(), 1);
    assert_eq!(tracker.next().await.unwrap().unwrap().len(), 2);
    assert!(tracker.next().await.is_none());
    server.finish().await;
}

const GETPROP_EMULATOR: &str = include_str!("../../tests/fixtures/adb/getprop-emulator.txt");

/// One shell v2 packet: id, `u32` little-endian length, data.
pub(crate) fn packet(id: u8, data: &[u8]) -> Vec<u8> {
    let mut out = vec![id];
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(data);
    out
}

/// Accept `host:transport:<serial>` and the service, returning the service request. The client's
/// close-stdin packet that follows a `shell,v2` service is left unread.
async fn accept_service_raw(conn: &mut FakeConn) -> String {
    accept_service_raw_on(conn).await.1
}

/// [`accept_service_raw`], and the request that chose the device (`host:transport:<serial>` or
/// `host:transport-id:<id>`).
async fn accept_service_raw_on(conn: &mut FakeConn) -> (String, String) {
    let transport = conn.read_request().await;
    assert!(transport.starts_with("host:transport:") || transport.starts_with("host:transport-id:"), "{transport}");
    conn.okay().await;
    let service = conn.read_request().await;
    conn.okay().await;
    (transport, service)
}

/// [`accept_service_raw`], and for a `shell,v2` service also read the close-stdin packet the
/// client sends at once. A fake that hangs up with those bytes unread makes the client see a
/// connection reset (macOS) instead of the end of the stream, and the test flakes.
pub(crate) async fn accept_service(conn: &mut FakeConn) -> String {
    accept_service_on(conn).await.1
}

/// [`accept_service`], and the request that chose the device ([`AdbTarget::service_prefix`]).
pub(crate) async fn accept_service_on(conn: &mut FakeConn) -> (String, String) {
    let (transport, service) = accept_service_raw_on(conn).await;
    if service.starts_with("shell,v2") {
        let mut close = [0u8; 5];
        conn.stream.read_exact(&mut close).await.expect("close-stdin packet");
        assert_eq!(close, [4, 0, 0, 0, 0]);
    }
    (transport, service)
}

/// Read until the client closes its side, what a handler does to wait for a dropped stream.
async fn read_until_closed(conn: &mut FakeConn) -> Vec<u8> {
    let mut rest = Vec::new();
    // A client that hangs up with bytes unread resets the connection (macOS): that is a hang-up too.
    let _ = conn.stream.read_to_end(&mut rest).await;
    rest
}

/// A server that plays `wire` as the answer to a shell v2 service and then hangs up.
async fn shell_server(wire: Vec<u8>) -> FakeAdb {
    FakeAdb::start(move |mut conn| {
        let wire = wire.clone();
        async move {
            assert_eq!(accept_service(&mut conn).await, "shell,v2,raw:ls");
            conn.stream.write_all(&wire).await.unwrap();
        }
    })
    .await
}

const WAIT: Duration = Duration::from_secs(5);

#[tokio::test]
async fn shell_v2_splits_streams_and_exit_code() {
    let wire = [packet(1, b"a\n"), packet(2, b"b"), packet(3, &[3])].concat();
    let server = shell_server(wire).await;
    let out = server.adb().shell("S1", "ls", WAIT).await.unwrap();
    assert_eq!(out, ShellOutput { stdout: b"a\n".to_vec(), stderr: b"b".to_vec(), code: 3 });
    server.finish().await;
}

#[tokio::test]
async fn shell_joins_output_packets_and_stops_at_exit() {
    // Split packets, an empty one, and bytes after the exit packet that must be ignored.
    let wire = [packet(1, b"he"), packet(2, b""), packet(1, b"llo\r\n"), packet(3, &[0]), packet(1, b"late")].concat();
    let server = shell_server(wire).await;
    let out = server.adb().shell("S1", "ls", WAIT).await.unwrap();
    assert_eq!(out.stdout, b"hello\r\n");
    assert_eq!(out.text(), "hello\n");
    assert_eq!(out.code, 0);
    server.finish().await;
}

#[tokio::test]
async fn shell_reassembles_packets_split_across_writes() {
    let wire = [packet(1, b"abcdef"), packet(3, &[7])].concat();
    let server = FakeAdb::start(move |mut conn| {
        let wire = wire.clone();
        async move {
            accept_service(&mut conn).await;
            conn.stream.set_nodelay(true).unwrap();
            // Two bytes at a time: every header and every body is cut.
            for piece in wire.chunks(2) {
                conn.stream.write_all(piece).await.unwrap();
                conn.stream.flush().await.unwrap();
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        }
    })
    .await;
    let out = server.adb().shell("S1", "ls", WAIT).await.unwrap();
    assert_eq!((out.stdout.as_slice(), out.code), (&b"abcdef"[..], 7));
    server.finish().await;
}

#[tokio::test]
async fn shell_closes_stdin_so_a_reading_command_ends() {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let server = FakeAdb::start(move |mut conn| {
        let tx = tx.clone();
        async move {
            accept_service_raw(&mut conn).await;
            let mut close = [0u8; 5];
            conn.stream.read_exact(&mut close).await.unwrap();
            tx.send(close).unwrap();
            conn.stream.write_all(&packet(3, &[0])).await.unwrap();
        }
    })
    .await;
    server.adb().shell("S1", "cat", WAIT).await.unwrap();
    assert_eq!(rx.recv().await.unwrap(), [4, 0, 0, 0, 0]);
    server.finish().await;
}

// The timeout tests run on the real clock: a paused one jumps ahead whenever the runtime idles on
// the socket, so the client could give up before the fake had read its request.
#[tokio::test]
async fn shell_times_out() {
    let server = FakeAdb::start(|mut conn| async move {
        accept_service(&mut conn).await;
        conn.stream.write_all(&packet(1, b"partial")).await.unwrap();
        // No exit packet: the command is still running. Ends when the client gives up.
        read_until_closed(&mut conn).await;
    })
    .await;
    let err = server.adb().shell("S1", "sleep 99", Duration::from_millis(300)).await.unwrap_err();
    assert!(matches!(&err, AdbError::Io(e) if e.kind() == io::ErrorKind::TimedOut), "{err:?}");
    server.finish().await;
}

#[tokio::test]
async fn shell_that_ends_without_an_exit_code_is_an_error() {
    let server = shell_server(packet(1, b"out")).await;
    let err = server.adb().shell("S1", "ls", WAIT).await.unwrap_err();
    assert!(matches!(err, AdbError::Protocol(_)), "{err:?}");
    server.finish().await;
}

#[tokio::test]
async fn shell_cut_off_inside_a_packet_is_an_io_error() {
    let mut wire = packet(1, b"abcdef");
    wire.truncate(8);
    let server = shell_server(wire).await;
    let err = server.adb().shell("S1", "ls", WAIT).await.unwrap_err();
    assert!(matches!(&err, AdbError::Io(e) if e.kind() == io::ErrorKind::UnexpectedEof), "{err:?}");
    server.finish().await;
}

#[tokio::test]
async fn shell_rejects_unknown_ids_and_absurd_lengths() {
    let unknown = shell_server(packet(9, b"x")).await;
    let err = unknown.adb().shell("S1", "ls", WAIT).await.unwrap_err();
    assert!(matches!(err, AdbError::Protocol(_)), "{err:?}");
    unknown.finish().await;

    // Header only, promising 4 GiB - 1.
    let huge = shell_server(vec![1, 0xff, 0xff, 0xff, 0xff]).await;
    let err = huge.adb().shell("S1", "ls", WAIT).await.unwrap_err();
    assert!(matches!(err, AdbError::Protocol(_)), "{err:?}");
    huge.finish().await;

    let empty_exit = shell_server(packet(3, b"")).await;
    let err = empty_exit.adb().shell("S1", "ls", WAIT).await.unwrap_err();
    assert!(matches!(err, AdbError::Protocol(_)), "{err:?}");
    empty_exit.finish().await;
}

#[tokio::test]
async fn shell_reports_a_refused_service() {
    let server = FakeAdb::start(|mut conn| async move {
        conn.read_request().await;
        conn.fail("device offline").await;
    })
    .await;
    let err = server.adb().shell("S1", "ls", WAIT).await.unwrap_err();
    assert!(matches!(&err, AdbError::Failed(m) if m == "device offline"), "{err:?}");
    server.finish().await;
}

#[tokio::test]
async fn exec_reads_binary_to_eof() {
    let server = FakeAdb::start(|mut conn| async move {
        assert_eq!(accept_service(&mut conn).await, "exec:screencap -p");
        conn.stream.write_all(&[0x89, 0x50, 0x4e]).await.unwrap();
    })
    .await;
    let png = server.adb().exec("S1", "screencap -p", WAIT).await.unwrap();
    assert_eq!(png, [0x89, 0x50, 0x4e]);
    server.finish().await;
}

#[tokio::test]
async fn exec_times_out_when_the_stream_never_ends() {
    let server = FakeAdb::start(|mut conn| async move {
        accept_service(&mut conn).await;
        read_until_closed(&mut conn).await;
    })
    .await;
    let err = server.adb().exec("S1", "cat", Duration::from_millis(300)).await.unwrap_err();
    assert!(matches!(&err, AdbError::Io(e) if e.kind() == io::ErrorKind::TimedOut), "{err:?}");
    server.finish().await;
}

#[tokio::test]
async fn getprop_asks_for_one_quoted_key_and_trims_the_newline() {
    let server = FakeAdb::start(|mut conn| async move {
        assert_eq!(accept_service(&mut conn).await, "shell,v2,raw:getprop 'ro.build.version.sdk'");
        conn.stream.write_all(&[packet(1, b"36\n"), packet(3, &[0])].concat()).await.unwrap();
    })
    .await;
    assert_eq!(server.adb().getprop("S1", "ro.build.version.sdk").await.unwrap(), "36");
    server.finish().await;
}

#[tokio::test]
async fn getprop_quotes_what_the_shell_would_split() {
    let server = FakeAdb::start(|mut conn| async move {
        assert_eq!(accept_service(&mut conn).await, r"shell,v2,raw:getprop 'a b'\''; reboot'");
        conn.stream.write_all(&[packet(1, b"\n"), packet(3, &[0])].concat()).await.unwrap();
    })
    .await;
    // An unset property prints just a newline.
    assert_eq!(server.adb().getprop("S1", "a b'; reboot").await.unwrap(), "");
    server.finish().await;
}

#[tokio::test]
async fn getprop_failure_carries_the_exit_code_and_stderr() {
    let server = FakeAdb::start(|mut conn| async move {
        accept_service(&mut conn).await;
        conn.stream.write_all(&[packet(2, b"getprop: boom\n"), packet(3, &[1])].concat()).await.unwrap();
    })
    .await;
    let err = server.adb().getprop("S1", "x").await.unwrap_err();
    assert!(
        matches!(&err, AdbError::Failed(m) if m.contains("exited with 1") && m.contains("getprop: boom")),
        "{err:?}"
    );
    server.finish().await;
}

#[test]
fn getprops_parses_brackets() {
    let props = shell::parse_getprop(GETPROP_EMULATOR);
    assert_eq!(props["ro.boot.qemu.avd_name"], "Pixel_9a-automation");
    assert_eq!(props["ro.build.version.sdk"], "36");
    // A value that runs over several lines, as it does in the real listing.
    assert_eq!(props["persist.sys.boot.reason.history"].lines().count(), 4);
    assert!(props["persist.sys.boot.reason.history"].starts_with("reboot,"));
    assert!(props.values().all(|v| !v.ends_with(']')));
    // Every `[key]:` line of the fixture is accounted for.
    let keys = GETPROP_EMULATOR.lines().filter(|l| l.starts_with('[')).count();
    assert_eq!(props.len(), keys);
}

#[test]
fn getprops_handles_empty_values_and_stray_lines() {
    let props = shell::parse_getprop("\n[a]: []\nnoise\n[b.c]: [x: [y]]\n[open]: [one\ntwo");
    assert_eq!(props["a"], "");
    assert_eq!(props["b.c"], "x: [y]");
    assert_eq!(props["open"], "one\ntwo");
    assert_eq!(props.len(), 3);
}

#[tokio::test]
async fn getprops_runs_a_plain_getprop() {
    let listing = "[ro.a]: [1]\n[ro.b]: [two]\n";
    let server = FakeAdb::start(move |mut conn| async move {
        assert_eq!(accept_service(&mut conn).await, "shell,v2,raw:getprop");
        conn.stream.write_all(&[packet(1, listing.as_bytes()), packet(3, &[0])].concat()).await.unwrap();
    })
    .await;
    let props = server.adb().getprops("S1").await.unwrap();
    assert_eq!(props.into_iter().collect::<Vec<_>>(), [("ro.a".into(), "1".into()), ("ro.b".into(), "two".into())]);
    server.finish().await;
}

#[tokio::test]
async fn shell_spawn_waits_for_the_exit_code_and_drains_output() {
    let server = FakeAdb::start(|mut conn| async move {
        assert_eq!(accept_service(&mut conn).await, "shell,v2,raw:am instrument -w x");
        let chatter: Vec<u8> =
            (0..50).flat_map(|i| packet(1 + (i % 2) as u8, b"INSTRUMENTATION_STATUS: x=1\n")).collect();
        conn.stream.write_all(&[chatter, packet(3, &[2])].concat()).await.unwrap();
    })
    .await;
    let mut child = server.adb().shell_spawn("S1", "am instrument -w x").await.unwrap();
    assert_eq!(child.wait().await.unwrap(), 2);
    server.finish().await;
}

#[tokio::test]
async fn shell_spawn_wait_survives_being_cancelled_mid_packet() {
    let wire = packet(3, &[5]);
    let (server, go) = {
        let go = Arc::new(Notify::new());
        let server = FakeAdb::start({
            let go = go.clone();
            move |mut conn| {
                let go = go.clone();
                let wire = wire.clone();
                async move {
                    accept_service(&mut conn).await;
                    // Header and half of nothing first, then the rest of the packet.
                    conn.stream.write_all(&wire[..3]).await.unwrap();
                    conn.stream.flush().await.unwrap();
                    go.notified().await;
                    conn.stream.write_all(&wire[3..]).await.unwrap();
                }
            }
        })
        .await;
        (server, go)
    };
    let mut child = server.adb().shell_spawn("S1", "sleep 1").await.unwrap();
    let cancelled = tokio::time::timeout(Duration::from_millis(100), child.wait()).await;
    assert!(cancelled.is_err(), "the packet is not complete yet");
    go.notify_one();
    assert_eq!(child.wait().await.unwrap(), 5);
    server.finish().await;
}

#[tokio::test]
async fn shell_spawn_wait_again_returns_the_same_exit_code() {
    let server = FakeAdb::start(|mut conn| async move {
        accept_service(&mut conn).await;
        conn.stream.write_all(&[packet(1, b"out\n"), packet(3, &[3])].concat()).await.unwrap();
    })
    .await;
    let mut child = server.adb().shell_spawn("S1", "am instrument -w x").await.unwrap();
    assert_eq!(child.wait().await.unwrap(), 3);
    // The stream is at its end now; the code is remembered, not read again.
    assert_eq!(child.wait().await.unwrap(), 3);
    assert_eq!(child.wait().await.unwrap(), 3);
    server.finish().await;
}

#[tokio::test]
async fn shell_spawn_keeps_only_the_tail_of_the_output() {
    let server = FakeAdb::start(|mut conn| async move {
        accept_service(&mut conn).await;
        // About 40 KiB of stdout, then one line on stderr, then the exit.
        let lines: Vec<u8> =
            (0..1000).flat_map(|i| packet(1, format!("line {i:04} {}\n", "x".repeat(30)).as_bytes())).collect();
        let wire = [lines, packet(2, b"INSTRUMENTATION_ABORTED: no such test\r\n"), packet(3, &[1])].concat();
        conn.stream.write_all(&wire).await.unwrap();
    })
    .await;
    let mut child = server.adb().shell_spawn("S1", "am instrument -w x").await.unwrap();
    assert_eq!(child.output_tail(), "");
    assert_eq!(child.wait().await.unwrap(), 1);
    let tail = child.output_tail();
    assert!(tail.len() <= 4096, "{}", tail.len());
    assert!(tail.len() > 4000, "the tail keeps what fits: {}", tail.len());
    assert!(tail.ends_with("INSTRUMENTATION_ABORTED: no such test\n"), "{tail:?}");
    assert!(tail.contains("line 0999"), "{tail:?}");
    assert!(!tail.contains("line 0000"), "{tail:?}");
    server.finish().await;
}

#[tokio::test]
async fn shell_spawn_wait_without_an_exit_code_is_an_error() {
    let server = FakeAdb::start(|mut conn| async move {
        accept_service(&mut conn).await;
        conn.stream.write_all(&packet(1, b"bye")).await.unwrap();
    })
    .await;
    let mut child = server.adb().shell_spawn("S1", "x").await.unwrap();
    let err = child.wait().await.unwrap_err();
    assert!(matches!(err, AdbError::Protocol(_)), "{err:?}");
    server.finish().await;
}

#[tokio::test]
async fn shell_spawn_kill_closes_the_stream() {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let server = FakeAdb::start(move |mut conn| {
        let tx = tx.clone();
        async move {
            accept_service_raw(&mut conn).await;
            // The close-stdin packet, then nothing until the client hangs up.
            tx.send(read_until_closed(&mut conn).await).unwrap();
        }
    })
    .await;
    let child = server.adb().shell_spawn("S1", "sleep 99").await.unwrap();
    child.kill();
    assert_eq!(rx.recv().await.unwrap(), [4, 0, 0, 0, 0]);
    server.finish().await;
}

/// What the fake device saw of one `sync:` upload.
#[derive(Debug)]
pub(crate) struct SyncUpload {
    /// The `SEND` payload: `<remote path>,<mode>`.
    pub(crate) send: String,
    /// Each `DATA` payload, in order.
    pub(crate) chunks: Vec<Vec<u8>>,
    /// The mtime that came with `DONE`.
    mtime: u32,
}

/// Play the device side of a `sync:` upload up to and including `DONE`; the caller answers.
pub(crate) async fn read_sync_upload(conn: &mut FakeConn) -> SyncUpload {
    let mut upload = SyncUpload { send: String::new(), chunks: Vec::new(), mtime: 0 };
    loop {
        let mut head = [0u8; 8];
        conn.stream.read_exact(&mut head).await.unwrap();
        let value = u32::from_le_bytes(head[4..].try_into().unwrap());
        match &head[..4] {
            b"SEND" => {
                let mut body = vec![0u8; value as usize];
                conn.stream.read_exact(&mut body).await.unwrap();
                upload.send = String::from_utf8(body).unwrap();
            }
            b"DATA" => {
                let mut body = vec![0u8; value as usize];
                conn.stream.read_exact(&mut body).await.unwrap();
                upload.chunks.push(body);
            }
            b"DONE" => {
                upload.mtime = value;
                return upload;
            }
            other => panic!("unexpected sync id {:?}", String::from_utf8_lossy(other)),
        }
    }
}

/// A file in the temp dir that is removed when the guard drops.
struct TempFile(std::path::PathBuf);

impl TempFile {
    fn new(name: &str, content: &[u8]) -> Self {
        let path = std::env::temp_dir().join(format!("ictl-android-test-{}-{name}", std::process::id()));
        std::fs::write(&path, content).unwrap();
        Self(path)
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[tokio::test]
async fn push_sends_chunks_and_done() {
    let content: Vec<u8> = (0..150_000u32).map(|i| (i % 251) as u8).collect();
    let file = TempFile::new("push.bin", &content);
    let mtime = std::fs::metadata(&file.0).unwrap().modified().unwrap();
    let mtime = mtime.duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as u32;
    let (tx, mut rx) = mpsc::unbounded_channel();
    let server = FakeAdb::start(move |mut conn| {
        let tx = tx.clone();
        async move {
            assert_eq!(accept_service(&mut conn).await, "sync:");
            tx.send(read_sync_upload(&mut conn).await).unwrap();
            conn.stream.write_all(&[b"OKAY".as_slice(), &[0; 4]].concat()).await.unwrap();
        }
    })
    .await;
    server.adb().push("S1", &file.0, "/data/local/tmp/push.bin", 0o644).await.unwrap();
    let upload = rx.recv().await.unwrap();
    // The mode is sent as a decimal st_mode of a regular file: 0o100644.
    assert_eq!(upload.send, "/data/local/tmp/push.bin,33188");
    assert_eq!(upload.chunks.iter().map(Vec::len).collect::<Vec<_>>(), [65536, 65536, 18928]);
    assert_eq!(upload.chunks.concat(), content);
    assert_eq!(upload.mtime, mtime);
    server.finish().await;
}

#[tokio::test]
async fn push_of_an_empty_file_sends_no_data() {
    let file = TempFile::new("empty.bin", b"");
    let (tx, mut rx) = mpsc::unbounded_channel();
    let server = FakeAdb::start(move |mut conn| {
        let tx = tx.clone();
        async move {
            accept_service(&mut conn).await;
            tx.send(read_sync_upload(&mut conn).await).unwrap();
            conn.stream.write_all(&[b"OKAY".as_slice(), &[0; 4]].concat()).await.unwrap();
        }
    })
    .await;
    server.adb().push("S1", &file.0, "/sdcard/e", 0o600).await.unwrap();
    let upload = rx.recv().await.unwrap();
    assert_eq!(upload.send, "/sdcard/e,33152");
    assert!(upload.chunks.is_empty());
    server.finish().await;
}

#[tokio::test]
async fn push_failure_carries_device_message() {
    let file = TempFile::new("fail.bin", b"hello");
    let server = FakeAdb::start(|mut conn| async move {
        accept_service(&mut conn).await;
        read_sync_upload(&mut conn).await;
        let message = "read-only file system";
        let wire = [b"FAIL".as_slice(), &(message.len() as u32).to_le_bytes(), message.as_bytes()].concat();
        conn.stream.write_all(&wire).await.unwrap();
    })
    .await;
    let err = server.adb().push("S1", &file.0, "/system/x", 0o644).await.unwrap_err();
    assert!(matches!(&err, AdbError::Failed(m) if m == "read-only file system"), "{err:?}");
    server.finish().await;
}

#[tokio::test]
async fn push_of_a_missing_file_fails_before_connecting() {
    // Nothing listens here: the error must be the missing file, not NotRunning.
    let addr: SocketAddr = "127.0.0.1:9".parse().unwrap();
    let missing = std::env::temp_dir().join("ictl-android-test-does-not-exist");
    let err = Adb::new(addr).push("S1", &missing, "/sdcard/x", 0o644).await.unwrap_err();
    assert!(matches!(&err, AdbError::Io(e) if e.kind() == io::ErrorKind::NotFound), "{err:?}");
}

#[tokio::test]
async fn push_with_an_unknown_answer_is_a_protocol_error() {
    let file = TempFile::new("odd.bin", b"x");
    let server = FakeAdb::start(|mut conn| async move {
        accept_service(&mut conn).await;
        read_sync_upload(&mut conn).await;
        conn.stream.write_all(b"WHAT\0\0\0\0").await.unwrap();
    })
    .await;
    let err = server.adb().push("S1", &file.0, "/sdcard/x", 0o644).await.unwrap_err();
    assert!(matches!(err, AdbError::Protocol(_)), "{err:?}");
    server.finish().await;
}

/// The services a fake device was asked for, in order, over `install`'s connections.
type Services = Arc<Mutex<Vec<String>>>;

/// A device for `install`: `sync:` accepts the upload; a shell command gets the next `(output,
/// exit code)` of `shell_answers` (`pm install` first, then `rm`). With `sync_fail`, the upload is
/// refused with that message.
async fn install_server(
    shell_answers: Vec<(&'static str, u8)>,
    sync_fail: Option<&'static str>,
) -> (FakeAdb, Services) {
    let services = Services::default();
    let answers = Arc::new(Mutex::new(shell_answers.into_iter()));
    let server = FakeAdb::start({
        let services = services.clone();
        move |mut conn| {
            let services = services.clone();
            let answers = answers.clone();
            async move {
                let service = accept_service(&mut conn).await;
                services.lock().unwrap().push(service.clone());
                if service == "sync:" {
                    read_sync_upload(&mut conn).await;
                    let wire = match sync_fail {
                        Some(m) => [b"FAIL".as_slice(), &(m.len() as u32).to_le_bytes(), m.as_bytes()].concat(),
                        None => [b"OKAY".as_slice(), &[0; 4]].concat(),
                    };
                    conn.stream.write_all(&wire).await.unwrap();
                } else {
                    let (out, code) = answers.lock().unwrap().next().expect("an unexpected extra shell command");
                    conn.stream.write_all(&[packet(1, out.as_bytes()), packet(3, &[code])].concat()).await.unwrap();
                }
            }
        }
    })
    .await;
    (server, services)
}

#[tokio::test]
async fn install_pushes_runs_pm_and_removes_the_temp_file() {
    let apk = TempFile::new("app.apk", b"PK-not-really");
    let name = apk.0.file_name().unwrap().to_str().unwrap().to_string();
    let (server, services) = install_server(vec![("Success\n", 0), ("", 0)], None).await;
    server.adb().install("S1", &apk.0).await.unwrap();
    let remote = format!("/data/local/tmp/ictl-{name}");
    assert_eq!(
        *services.lock().unwrap(),
        [
            "sync:".to_string(),
            format!("shell,v2,raw:pm install -r -g '{remote}'"),
            format!("shell,v2,raw:rm -f '{remote}'")
        ]
    );
    server.finish().await;
}

#[tokio::test]
async fn install_reports_pm_output_verbatim() {
    let apk = TempFile::new("blocked.apk", b"PK");
    let (server, services) =
        install_server(vec![("Failure [INSTALL_FAILED_USER_RESTRICTED]\n", 1), ("", 0)], None).await;
    let err = server.adb().install("S1", &apk.0).await.unwrap_err();
    assert!(matches!(&err, AdbError::Failed(m) if m == "Failure [INSTALL_FAILED_USER_RESTRICTED]"), "{err:?}");
    {
        let services = services.lock().unwrap();
        assert_eq!(services.len(), 3, "{services:?}");
        assert!(services[2].starts_with("shell,v2,raw:rm -f "), "rm runs after pm: {services:?}");
    }
    server.finish().await;
}

/// A device whose `pm install` writes `stdout` and `stderr` (shell v2 packets), then exits with `code`.
async fn pm_output_server(stdout: &'static str, stderr: &'static str, code: u8) -> FakeAdb {
    FakeAdb::start(move |mut conn| async move {
        let service = accept_service(&mut conn).await;
        if service == "sync:" {
            read_sync_upload(&mut conn).await;
            conn.stream.write_all(&[b"OKAY".as_slice(), &[0; 4]].concat()).await.unwrap();
        } else if service.contains("pm install") {
            let wire = [packet(1, stdout.as_bytes()), packet(2, stderr.as_bytes()), packet(3, &[code])].concat();
            conn.stream.write_all(&wire).await.unwrap();
        } else {
            conn.stream.write_all(&packet(3, &[0])).await.unwrap();
        }
    })
    .await
}

#[tokio::test]
async fn install_failure_text_is_stdout_then_stderr_without_carriage_returns() {
    let apk = TempFile::new("both.apk", b"PK");
    let server = pm_output_server("Performing Streamed Install\r\n", "Failure [X]\r\n", 1).await;
    let err = server.adb().install("S1", &apk.0).await.unwrap_err();
    assert!(matches!(&err, AdbError::Failed(m) if m == "Performing Streamed Install\nFailure [X]"), "{err:?}");
    server.finish().await;
}

#[tokio::test]
async fn install_failure_with_only_stderr_is_that_text() {
    let apk = TempFile::new("stderr.apk", b"PK");
    let server = pm_output_server("", "Error: Can't find service: package\n", 255).await;
    let err = server.adb().install("S1", &apk.0).await.unwrap_err();
    assert!(matches!(&err, AdbError::Failed(m) if m == "Error: Can't find service: package"), "{err:?}");
    server.finish().await;
}

#[tokio::test]
async fn install_failure_without_any_output_names_the_exit_code() {
    let apk = TempFile::new("silent.apk", b"PK");
    let server = pm_output_server("", "", 7).await;
    let err = server.adb().install("S1", &apk.0).await.unwrap_err();
    assert!(matches!(&err, AdbError::Failed(m) if m.contains('7') && m.contains("pm install")), "{err:?}");
    server.finish().await;
}

#[tokio::test]
async fn install_times_out_a_push_that_never_gets_an_answer_and_still_cleans_up() {
    let apk = TempFile::new("stall.apk", b"PK");
    let services = Services::default();
    let server = FakeAdb::start({
        let services = services.clone();
        move |mut conn| {
            let services = services.clone();
            async move {
                let service = accept_service(&mut conn).await;
                services.lock().unwrap().push(service.clone());
                if service == "sync:" {
                    // Takes the upload and never answers; ends when the client hangs up.
                    read_sync_upload(&mut conn).await;
                    read_until_closed(&mut conn).await;
                } else {
                    conn.stream.write_all(&packet(3, &[0])).await.unwrap();
                }
            }
        }
    })
    .await;
    let err = server.adb().install_bounded(&"S1".into(), &apk.0, Duration::from_millis(300)).await.unwrap_err();
    assert!(matches!(&err, AdbError::Io(e) if e.kind() == io::ErrorKind::TimedOut), "{err:?}");
    {
        let services = services.lock().unwrap();
        assert_eq!(services.len(), 2, "{services:?}");
        assert!(services[1].starts_with("shell,v2,raw:rm -f "), "{services:?}");
    }
    server.finish().await;
}

#[tokio::test]
async fn install_removes_the_temp_file_when_the_push_fails() {
    let apk = TempFile::new("nospace.apk", b"PK");
    let (server, services) = install_server(vec![("", 0)], Some("No space left on device")).await;
    let err = server.adb().install("S1", &apk.0).await.unwrap_err();
    assert!(matches!(&err, AdbError::Failed(m) if m == "No space left on device"), "{err:?}");
    {
        let services = services.lock().unwrap();
        assert_eq!(services.len(), 2, "no pm install after a failed push: {services:?}");
        assert!(services[1].starts_with("shell,v2,raw:rm -f "), "{services:?}");
    }
    server.finish().await;
}

#[tokio::test]
async fn install_keeps_the_original_error_when_rm_fails() {
    let apk = TempFile::new("rmfail.apk", b"PK");
    let (server, _) =
        install_server(vec![("Failure [INSTALL_FAILED_INVALID_APK]\n", 1), ("rm: boom\n", 1)], None).await;
    let err = server.adb().install("S1", &apk.0).await.unwrap_err();
    assert!(matches!(&err, AdbError::Failed(m) if m.contains("INSTALL_FAILED_INVALID_APK")), "{err:?}");
    server.finish().await;
}

#[tokio::test]
async fn install_quotes_an_awkward_file_name() {
    let apk = TempFile::new("it's.apk", b"PK");
    let name = apk.0.file_name().unwrap().to_str().unwrap().to_string();
    let (server, services) = install_server(vec![("Success\n", 0), ("", 0)], None).await;
    server.adb().install("S1", &apk.0).await.unwrap();
    let quoted = shell::sh_quote(&format!("/data/local/tmp/ictl-{name}"));
    assert_eq!(services.lock().unwrap()[1], format!("shell,v2,raw:pm install -r -g {quoted}"));
    server.finish().await;
}

#[tokio::test]
#[should_panic(expected = "handler boom")]
async fn finish_surfaces_a_handler_panic() {
    let server = FakeAdb::start(|mut conn| async move {
        conn.read_request().await;
        conn.reply("0029").await;
        // After the client already got its answer: only `finish` can see this.
        panic!("handler boom");
    })
    .await;
    assert_eq!(server.adb().host("host:version").await.unwrap(), "0029");
    server.finish().await;
}

/// A server that answers one `host:` request with `reply` and checks the request it got.
async fn host_server(request: &'static str, reply: &'static str) -> FakeAdb {
    FakeAdb::start(move |mut conn| async move {
        assert_eq!(conn.read_request().await, request);
        conn.reply(reply).await;
    })
    .await
}

#[tokio::test]
async fn connect_sends_host_connect_and_accepts_connected() {
    let server = host_server("host:connect:192.0.2.10:5555", "connected to 192.0.2.10:5555").await;
    assert!(server.adb().connect("192.0.2.10:5555").await.is_ok());
    server.finish().await;
}

#[tokio::test]
async fn connect_accepts_already_connected() {
    let server = host_server("host:connect:192.0.2.10:5555", "already connected to 192.0.2.10:5555").await;
    assert!(server.adb().connect("192.0.2.10:5555").await.is_ok());
    server.finish().await;
}

#[tokio::test]
async fn connect_failure_carries_adbs_words() {
    let server =
        host_server("host:connect:192.0.2.10:5555", "failed to connect to '192.0.2.10:5555': Connection refused").await;
    let err = server.adb().connect("192.0.2.10:5555").await.unwrap_err();
    assert!(matches!(&err, AdbError::Failed(m) if m.contains("Connection refused")), "{err:?}");
    server.finish().await;
}

#[tokio::test]
async fn disconnect_sends_host_disconnect() {
    let server = host_server("host:disconnect:192.0.2.10:5555", "disconnected 192.0.2.10:5555").await;
    assert!(server.adb().disconnect("192.0.2.10:5555").await.is_ok());
    server.finish().await;
}

#[tokio::test]
async fn disconnect_of_an_unknown_address_is_ok() {
    let server = FakeAdb::start(|mut conn| async move {
        assert_eq!(conn.read_request().await, "host:disconnect:192.0.2.10:5555");
        conn.fail("no such device '192.0.2.10:5555'").await;
    })
    .await;
    assert!(server.adb().disconnect("192.0.2.10:5555").await.is_ok());
    server.finish().await;
}

#[tokio::test]
async fn disconnect_still_reports_other_failures() {
    let server = FakeAdb::start(|mut conn| async move {
        conn.read_request().await;
        conn.fail("protocol fault").await;
    })
    .await;
    let err = server.adb().disconnect("192.0.2.10:5555").await.unwrap_err();
    assert!(matches!(&err, AdbError::Failed(m) if m == "protocol fault"), "{err:?}");
    server.finish().await;
}

/// A server that takes `host:transport-id:7` and `service`, writes `text` and hangs up.
async fn restart_server(service: &'static str, text: &'static str) -> FakeAdb {
    FakeAdb::start(move |mut conn| async move {
        let (transport, got) = accept_service_on(&mut conn).await;
        assert_eq!(transport, "host:transport-id:7");
        assert_eq!(got, service);
        conn.stream.write_all(text.as_bytes()).await.unwrap();
    })
    .await
}

#[tokio::test]
async fn tcpip_opens_the_service_on_the_target() {
    let server = restart_server("tcpip:5555", "restarting in TCP mode port: 5555\n").await;
    assert!(server.adb().tcpip(AdbTarget::new("0A1B2C3D4E5F", Some(7)), 5555).await.is_ok());
    server.finish().await;

    let server = restart_server("tcpip:5555", "error: closed").await;
    let err = server.adb().tcpip(AdbTarget::new("0A1B2C3D4E5F", Some(7)), 5555).await.unwrap_err();
    assert!(matches!(&err, AdbError::Failed(m) if m.contains("error: closed")), "{err:?}");
    server.finish().await;
}

#[tokio::test]
async fn usb_opens_the_service() {
    let server = restart_server("usb:", "restarting in USB mode\n").await;
    assert!(server.adb().usb(AdbTarget::new("0A1B2C3D4E5F", Some(7))).await.is_ok());
    server.finish().await;
}

/// A server that takes `tcpip:5555` on transport 7, writes `text`, and then resets the connection
/// (adbd restarting cuts it): an I/O error at the client once what was written has been read.
async fn cut_restart_server(text: &'static str) -> FakeAdb {
    FakeAdb::start(move |mut conn| async move {
        let (_, got) = accept_service_on(&mut conn).await;
        assert_eq!(got, "tcpip:5555");
        conn.stream.write_all(text.as_bytes()).await.unwrap();
        conn.stream.flush().await.unwrap();
        // what was written is read before the reset comes
        tokio::time::sleep(Duration::from_millis(200)).await;
        conn.stream.set_zero_linger().unwrap();
    })
    .await
}

/// adbd said it restarts, then the stream broke: it did restart, so that is success. A stream
/// that broke before it said so is the error it was.
#[tokio::test]
async fn a_restart_said_before_the_stream_broke_is_success() {
    let server = cut_restart_server("restarting in TCP mode port: 5555\n").await;
    assert!(server.adb().tcpip(AdbTarget::new("0A1B2C3D4E5F", Some(7)), 5555).await.is_ok());
    server.finish().await;

    let server = cut_restart_server("").await;
    let err = server.adb().tcpip(AdbTarget::new("0A1B2C3D4E5F", Some(7)), 5555).await.unwrap_err();
    assert!(matches!(&err, AdbError::Io(_)), "{err:?}");
    server.finish().await;
}
