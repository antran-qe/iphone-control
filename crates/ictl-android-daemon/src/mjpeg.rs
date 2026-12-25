//! The UiAutomator2 agent's MJPEG picture for the control page ([`ictl_protocol::Request::MjpegStream`]), as the iOS
//! daemon relays WDA's (`ictl-daemon/src/mjpeg.rs`).
//!
//! The agent serves its screen on the device's port 7810 ([`ictl_android::u2::open_mjpeg`]); its bytes are passed to
//! the page as they are. The stream uses the route published when the controlled device's agent was ready
//! ([`Daemon::mjpeg_route`]): another device, another connection to it or another agent ends it. Opening and relaying
//! take no device lock, so the picture goes on during a long command and a command never waits for the picture.

use std::fmt::Display;
use std::future::Future;
use std::time::Duration;

use ictl_android::adb::AdbTarget;
use ictl_android::u2;
use ictl_protocol::Response;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::watch;

use crate::core::Daemon;

/// Opening the agent's picture port through adb and sending the request, at most
const OPEN_TIMEOUT: Duration = Duration::from_secs(8);
/// No byte from the agent for this long ends the stream (the viewer's `STREAM_IDLE`). The agent sends the last frame
/// again while the screen stays still (measured on the emulator), so silence this long is an agent that lost its
/// picture (UiAutomation gone, say), not a still screen: the page asks again and gets a stream from the agent as it is
/// then
const MJPEG_IDLE: Duration = Duration::from_secs(8);
/// Read buffer of the relay's worker (a whole JPEG frame in one copy)
const RELAY_BUF_BYTES: usize = 256 * 1024;

/// Where the picture comes from: the agent running on the device controlled ([`crate::core::Inner::mjpeg_route`])
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MjpegRoute {
    pub udid: String,
    /// adb's way to the device the agent was started on
    pub target: AdbTarget,
    /// Which agent ([`crate::supervise`]): one started again on the same connection is another route
    pub agent: u64,
}

/// Serves one [`ictl_protocol::Request::MjpegStream`] connection until either side closes it, or the route changes.
/// `task`: the AI task the request came with, which is refused
pub(crate) async fn stream(
    d: &Daemon,
    reader: impl AsyncRead + Unpin + Send + 'static,
    w: impl AsyncWrite + Unpin + Send + 'static,
    expect_udid: Option<String>,
    task: Option<String>,
) {
    let adb = d.cfg.adb.clone();
    let open = move |route: MjpegRoute| async move { u2::open_mjpeg(&adb, &route.target).await };
    serve(d, reader, w, expect_udid, task, open).await
}

/// [`stream`], the agent's port opened by `open`
async fn serve<P, E, F>(
    d: &Daemon,
    reader: impl AsyncRead + Unpin + Send + 'static,
    mut w: impl AsyncWrite + Unpin + Send + 'static,
    expect_udid: Option<String>,
    task: Option<String>,
    open: impl FnOnce(MjpegRoute) -> F,
) where
    P: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    E: Display,
    F: Future<Output = Result<P, E>>,
{
    // the viewer never sends a task's token; a scoped task mustn't see the other apps' screens
    if task.is_some() {
        let e = ictl_l10n::tr!("AI 任务不能打开画面流", "An AI task can't open the picture stream");
        return answer(&mut w, Response::error(e)).await;
    }
    let mut routes = d.mjpeg_route.subscribe();
    let route = match selected(d, expect_udid.as_deref(), &mut routes) {
        Ok(route) => route,
        Err(e) => return answer(&mut w, Response::error(e)).await,
    };
    let until = async {
        let _ = routes.changed().await;
    };
    tokio::pin!(until);
    let phone = tokio::select! {
        biased;
        () = &mut until => return answer(&mut w, Response::error(route_changed())).await,
        opened = tokio::time::timeout(OPEN_TIMEOUT, open(route)) => match opened {
            Ok(Ok(phone)) => phone,
            Ok(Err(e)) => {
                let e = ictl_l10n::trf!(
                    "打开 UiAutomator2 代理的画面失败：{e}",
                    "Opening the UiAutomator2 agent's picture failed: {e}"
                );
                return answer(&mut w, Response::error(e)).await;
            }
            Err(_) => {
                let e = ictl_l10n::tr!(
                    "打开 UiAutomator2 代理的画面超时",
                    "Opening the UiAutomator2 agent's picture timed out"
                );
                return answer(&mut w, Response::error(e)).await;
            }
        },
    };
    let mut line = serde_json::to_string(&Response::text("streaming")).unwrap_or_default();
    line.push('\n');
    if w.write_all(line.as_bytes()).await.is_err() {
        return;
    }
    if relay(phone, reader, w, until).await == Ended::Stalled {
        tracing::warn!(
            "{}",
            ictl_l10n::log_trf!(
                "UiAutomator2 代理的画面 {} 秒没有数据，结束画面流",
                "The UiAutomator2 agent's picture sent nothing for {} s, ending the stream",
                MJPEG_IDLE.as_secs()
            )
        );
    }
}

async fn answer(w: &mut (impl AsyncWrite + Unpin), r: Response) {
    let mut line = serde_json::to_string(&r).unwrap_or_default();
    line.push('\n');
    let _ = w.write_all(line.as_bytes()).await;
}

/// The words of the iOS daemon's (`ictl-daemon/src/mjpeg.rs`)
fn route_changed() -> &'static str {
    ictl_l10n::tr!("正在控制的设备或连接变了", "The controlled device or connection changed")
}

/// The route to stream from: the one published now, for the device the page shows (`expect_udid`, in any case)
fn selected(
    d: &Daemon,
    expect_udid: Option<&str>,
    routes: &mut watch::Receiver<Option<MjpegRoute>>,
) -> Result<MjpegRoute, String> {
    let udid = d.controlled_udid().ok_or(ictl_l10n::tr!("手机未连接", "Phone not connected"))?;
    if expect_udid.is_some_and(|u| !u.eq_ignore_ascii_case(&udid)) {
        return Err(route_changed().into());
    }
    let route = routes
        .borrow_and_update()
        .clone()
        .ok_or(ictl_l10n::tr!("UiAutomator2 代理还未就绪", "The UiAutomator2 agent is not ready"))?;
    if !route.udid.eq_ignore_ascii_case(&udid) {
        return Err(route_changed().into());
    }
    Ok(route)
}

/// Why a relay ended
#[derive(Debug, PartialEq, Eq)]
enum Ended {
    /// The route changed, or the stream was otherwise told to end
    Told,
    /// The agent closed its side, or the page can't be written to
    Closed,
    /// The page went away
    PageGone,
    /// Nothing from the agent for [`MJPEG_IDLE`]
    Stalled,
}

/// Passes what the agent sends to the page on a worker task (`tokio::spawn`, a [`RELAY_BUF_BYTES`] buffer), as the
/// iOS daemon does. The page sends nothing after its request: end of input from it means it went away (on a stream
/// that stalled, nothing written would fail to show that)
async fn relay(
    phone: impl AsyncRead + AsyncWrite + Unpin + Send + 'static,
    mut page_r: impl AsyncRead + Unpin + Send + 'static,
    mut page_w: impl AsyncWrite + Unpin + Send + 'static,
    until: impl Future<Output = ()>,
) -> Ended {
    let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
    // cancellation: the outer future dropped (the daemon stopping aborts the connection's task) drops `stop_tx`,
    // which resolves `stop_rx`: the worker ends at once and lets go of both sides
    let mut worker = tokio::spawn(async move {
        let (from_phone, _to_phone) = tokio::io::split(phone);
        let mut from_phone = BufReader::with_capacity(RELAY_BUF_BYTES, from_phone);
        tokio::select! {
            biased;
            _ = stop_rx => Ended::Told,
            ended = pass(&mut from_phone, &mut page_w) => ended,
            _ = async {
                let mut b = [0u8; 64];
                while matches!(page_r.read(&mut b).await, Ok(n) if n > 0) {}
            } => Ended::PageGone,
        }
    });
    tokio::select! {
        biased;
        () = until => {
            let _ = stop_tx.send(());
            let _ = (&mut worker).await;
            Ended::Told
        }
        ended = &mut worker => ended.unwrap_or(Ended::Closed),
    }
}

/// Copies `from` to `to` until `from` ends, `to` fails, or `from` sends nothing for [`MJPEG_IDLE`]
async fn pass(from: &mut (impl AsyncBufRead + Unpin), to: &mut (impl AsyncWrite + Unpin)) -> Ended {
    loop {
        let n = match tokio::time::timeout(MJPEG_IDLE, from.fill_buf()).await {
            Err(_) => return Ended::Stalled,
            Ok(Err(_)) => return Ended::Closed,
            Ok(Ok([])) => return Ended::Closed,
            Ok(Ok(chunk)) => {
                if to.write_all(chunk).await.is_err() {
                    return Ended::Closed;
                }
                chunk.len()
            }
        };
        from.consume(n);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use ictl_android::adb::AdbTarget;
    use ictl_protocol::DeviceState;
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, DuplexStream};
    use tokio::task::JoinHandle;

    use super::*;
    use crate::dev::Dev;
    use crate::dispatch::tests::{self as rigs, Rig};
    use crate::supervise::Conn;

    const STREAMING: &str = r#"{"kind":"text","text":"streaming"}"#;
    const WAIT: Duration = Duration::from_secs(2);

    /// The agent's picture as measured on the emulator: an HTTP/1.0 head, then parts behind `--BoundaryString`, each
    /// with its `Content-Length` and `\r\n\r\n` after the JPEG
    fn picture() -> Vec<u8> {
        let mut b = b"HTTP/1.0 200 OK\r\nServer: appium-uiautomator2-server\r\nConnection: close\r\nContent-Type: \
                      multipart/x-mixed-replace; boundary=--BoundaryString\r\n\r\n"
            .to_vec();
        for jpeg in [&b"\xff\xd8\xff\xe0\x01\x02\xff\xd9"[..], &b"\xff\xd8\x03\xff\xd9"[..]] {
            let head = format!("--BoundaryString\r\nContent-type: image/jpg\r\nContent-Length: {}\r\n\r\n", jpeg.len());
            b.extend_from_slice(head.as_bytes());
            b.extend_from_slice(jpeg);
            b.extend_from_slice(b"\r\n\r\n");
        }
        b
    }

    /// One stream asked of `r`'s daemon: the agent's side of the picture (`phone`), the page's (`page`, buffered past
    /// the daemon's line) and what was opened
    struct Asked {
        phone: DuplexStream,
        page: BufReader<DuplexStream>,
        served: JoinHandle<()>,
        opened: Arc<Mutex<Vec<AdbTarget>>>,
    }

    fn ask(r: &Rig, expect_udid: Option<&str>, task: Option<&str>) -> Asked {
        let (phone, phone_end) = tokio::io::duplex(64 * 1024);
        let (page, client) = tokio::io::duplex(64 * 1024);
        let (client_r, client_w) = tokio::io::split(client);
        let opened = Arc::new(Mutex::new(Vec::new()));
        let (d, seen) = (r.d.clone(), opened.clone());
        let (expect_udid, task) = (expect_udid.map(str::to_owned), task.map(str::to_owned));
        let served = tokio::spawn(ictl_l10n::scope(ictl_l10n::Lang::En, async move {
            let open = move |route: MjpegRoute| async move {
                seen.lock().unwrap().push(route.target);
                Ok::<_, String>(phone_end)
            };
            serve(&d, client_r, client_w, expect_udid, task, open).await
        }));
        Asked { phone, page: BufReader::new(page), served, opened }
    }

    impl Asked {
        /// The daemon's answer line
        async fn line(&mut self) -> String {
            let mut line = String::new();
            tokio::time::timeout(WAIT, self.page.read_line(&mut line)).await.expect("a line").unwrap();
            line.trim_end().to_owned()
        }

        async fn ended(self) {
            tokio::time::timeout(WAIT, self.served).await.expect("the stream ended").unwrap();
        }
    }

    fn error_of(line: &str) -> String {
        match serde_json::from_str::<ictl_protocol::Response>(line).unwrap() {
            ictl_protocol::Response::Error { message, .. } => message,
            other => panic!("not an error: {other:?}"),
        }
    }

    /// The agent's side was let go of: reading it ends
    async fn closed(phone: &mut DuplexStream) {
        let n = tokio::time::timeout(WAIT, phone.read(&mut [0u8; 16])).await.expect("closed").unwrap();
        assert_eq!(n, 0);
    }

    #[tokio::test]
    async fn the_agents_picture_is_relayed_unchanged() {
        let r = rigs::rig(rigs::device()).await;
        let mut s = ask(&r, None, None);
        assert_eq!(s.line().await, STREAMING);
        assert_eq!(*s.opened.lock().unwrap(), [AdbTarget::new("emulator-5554", Some(1))], "on the agent's transport");
        let sent = picture();
        s.phone.write_all(&sent).await.unwrap();
        let mut got = vec![0u8; sent.len()];
        tokio::time::timeout(WAIT, s.page.read_exact(&mut got)).await.unwrap().unwrap();
        assert_eq!(got, sent);
    }

    #[tokio::test]
    async fn no_ready_agent_is_refused() {
        let r = rigs::rig_with(None, DeviceState::WdaStarting { last_error: None }).await;
        let mut s = ask(&r, None, None);
        assert_eq!(error_of(&s.line().await), "The UiAutomator2 agent is not ready");
        assert!(s.opened.lock().unwrap().is_empty(), "nothing opened");
        s.ended().await;
        assert_eq!(
            ictl_l10n::with_lang(ictl_l10n::Lang::Zh, || ictl_l10n::tr!(
                "UiAutomator2 代理还未就绪",
                "The UiAutomator2 agent is not ready"
            )),
            "UiAutomator2 代理还未就绪"
        );
    }

    #[tokio::test]
    async fn another_device_is_refused() {
        let r = rigs::rig(rigs::device()).await;
        let mut s = ask(&r, Some("emulator:ictl-ci"), None);
        assert_eq!(error_of(&s.line().await), "The controlled device or connection changed");
        assert!(s.opened.lock().unwrap().is_empty(), "nothing opened");
        s.ended().await;
        // the device's name in other letters is the same device
        let mut s = ask(&r, Some(&rigs::EMULATOR.to_uppercase()), None);
        assert_eq!(s.line().await, STREAMING);
        // no device at all
        {
            let mut g = r.d.inner.lock().await;
            r.d.set_current(&mut g, None);
            r.d.publish(&g);
        }
        let mut s = ask(&r, None, None);
        assert_eq!(error_of(&s.line().await), "Phone not connected");
        assert!(s.opened.lock().unwrap().is_empty(), "nothing opened");
    }

    /// An AI task's request isn't given the picture: a scoped task mustn't see other apps' screens
    #[tokio::test]
    async fn a_task_can_t_open_the_stream() {
        let r = rigs::rig(rigs::device()).await;
        let mut s = ask(&r, None, Some("token"));
        assert_eq!(error_of(&s.line().await), "An AI task can't open the picture stream");
        assert!(s.opened.lock().unwrap().is_empty(), "nothing opened");
        s.ended().await;
    }

    /// The agent started again (same device, same connection) is another route: the stream on the one before ends,
    /// still screen or not. A publish that changes nothing doesn't end it
    #[tokio::test]
    async fn the_stream_ends_when_the_route_changes() {
        let r = rigs::rig(rigs::device()).await;
        let mut s = ask(&r, None, None);
        assert_eq!(s.line().await, STREAMING);
        r.d.publish(&*r.d.inner.lock().await);
        assert!(tokio::time::timeout(Duration::from_millis(50), &mut s.served).await.is_err(), "goes on");
        {
            let mut g = r.d.inner.lock().await;
            let conn = Conn::of(g.current.as_ref().unwrap());
            g.agent.install(conn, Dev::Fake(Box::new(rigs::device())));
            r.d.publish(&g);
        }
        let Asked { mut phone, mut page, served, .. } = s;
        tokio::time::timeout(WAIT, served).await.expect("ended by the new route").unwrap();
        let mut rest = Vec::new();
        page.read_to_end(&mut rest).await.unwrap();
        assert!(rest.is_empty(), "{rest:?}");
        closed(&mut phone).await;
    }

    /// The device controlled changes (another one now, or none: unplugged): the stream open on the one before ends,
    /// with end of input on both sides, for the page to ask for the picture of the one it shows
    #[tokio::test]
    async fn the_stream_ends_when_the_device_changes() {
        use std::collections::BTreeMap;

        use ictl_android::identity::DeviceId;

        use crate::core::Current;
        use crate::devices;

        for next in [Some("emulator:ictl-ci"), None] {
            let r = rigs::rig(rigs::device()).await;
            let mut s = ask(&r, None, None);
            assert_eq!(s.line().await, STREAMING);
            {
                let mut g = r.d.inner.lock().await;
                let next = next.map(|name| {
                    let id = DeviceId::parse(name).unwrap();
                    let props: BTreeMap<String, String> = BTreeMap::new();
                    let info = devices::device_info(&id, &props);
                    Current { id, serial: "emulator-5556".into(), transport_id: Some(2), read: None, info, props }
                });
                r.d.set_current(&mut g, next);
                r.d.publish(&g);
            }
            let Asked { mut phone, mut page, served, .. } = s;
            tokio::time::timeout(WAIT, served).await.expect("ended with the device").unwrap();
            let mut rest = Vec::new();
            page.read_to_end(&mut rest).await.unwrap();
            assert!(rest.is_empty(), "{next:?}: {rest:?}");
            closed(&mut phone).await;
        }
    }

    /// The agent lost its picture (UiAutomation gone): it sends nothing at all, still screen included (it sends the
    /// last frame again), so the stream ends after `MJPEG_IDLE` with a warning, for the page to ask again
    #[tokio::test(start_paused = true)]
    async fn a_stalled_picture_ends_the_stream() {
        let warnings = Arc::new(AtomicUsize::new(0));
        let _log = tracing::subscriber::set_default(CountWarnings(warnings.clone()));
        let r = rigs::rig(rigs::device()).await;
        let mut s = ask(&r, None, None);
        assert_eq!(s.line().await, STREAMING);
        let sent = picture();
        s.phone.write_all(&sent).await.unwrap();
        let mut got = vec![0u8; sent.len()];
        s.page.read_exact(&mut got).await.unwrap();
        let last = tokio::time::Instant::now();
        let Asked { mut phone, served, .. } = s;
        tokio::time::timeout(MJPEG_IDLE + Duration::from_secs(1), served).await.expect("ended").unwrap();
        assert!(last.elapsed() >= MJPEG_IDLE, "{:?}", last.elapsed());
        assert_eq!(warnings.load(Ordering::SeqCst), 1);
        closed(&mut phone).await;
    }

    #[tokio::test]
    async fn the_stream_ends_when_the_client_goes_away() {
        let r = rigs::rig(rigs::device()).await;
        let mut s = ask(&r, None, None);
        assert_eq!(s.line().await, STREAMING);
        let Asked { mut phone, page, served, .. } = s;
        drop(page);
        tokio::time::timeout(WAIT, served).await.expect("ended with the page").unwrap();
        closed(&mut phone).await;
    }

    /// The connection's task dropped (the daemon stopping aborts it): the relay's worker lets go of the agent's side too
    #[tokio::test]
    async fn an_aborted_stream_lets_go_of_the_agent() {
        let r = rigs::rig(rigs::device()).await;
        let mut s = ask(&r, None, None);
        assert_eq!(s.line().await, STREAMING);
        s.served.abort();
        closed(&mut s.phone).await;
    }

    /// Counts `WARN` events, without `tracing-subscriber` (as `ictl-fs`'s tests do)
    struct CountWarnings(Arc<AtomicUsize>);

    impl tracing::Subscriber for CountWarnings {
        fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
            *metadata.level() == tracing::Level::WARN
        }
        fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }
        fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}
        fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}
        fn event(&self, event: &tracing::Event<'_>) {
            if *event.metadata().level() == tracing::Level::WARN {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }
        fn enter(&self, _span: &tracing::span::Id) {}
        fn exit(&self, _span: &tracing::span::Id) {}
    }
}
