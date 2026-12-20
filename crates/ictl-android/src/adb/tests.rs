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

    let mut stream = server.adb().open("S1", "shell,v2,raw:echo hi").await.unwrap();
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
    let err = server.adb().open("S1", "shell:true").await.err().unwrap();
    assert!(matches!(&err, AdbError::Failed(m) if m == "device 'S1' not found"), "{err:?}");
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
    let err = server.adb().open("S1", "tcp:6790").await.err().unwrap();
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
    server.finish().await;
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
