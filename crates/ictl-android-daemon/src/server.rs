//! The control socket: one JSON request per line, one JSON response per line, the same protocol and limits as the
//! iOS daemon (`ictl-daemon/src/lib.rs`).

use std::future::Future;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use anyhow::bail;
use ictl_android::adb::Adb;
use ictl_notify::run_state::{AbnormalRestart, RestartAlert, RunState};
use ictl_protocol::{Request, RequestEnvelope, Response, instance, stopping_marker};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::sync::Notify;
use tokio::task::{JoinHandle, JoinSet};
use tokio_util::sync::CancellationToken;

use crate::devices::{ADB_TIMEOUT, within};
use crate::notify::{self, Event, NOTIFY_DRAIN};
use crate::{CallCtx, Config, Daemon, core, dispatch, mjpeg, registry};

/// The longest request line (a normal one is under 1 KB; typed text too)
const MAX_REQUEST_LINE: u64 = 1024 * 1024;
/// How long a starting daemon waits for the one before it to let go of the socket (it may still be stopping)
const INSTANCE_WAIT: Duration = Duration::from_secs(15);
/// Idle timeout waiting for the next JSON request line on a control connection
const CONN_IDLE_TIMEOUT: Duration = Duration::from_secs(30);
/// Write timeout flushing a single JSON response line on a control connection
const CONN_WRITE_TIMEOUT: Duration = Duration::from_secs(10);
/// Clients served at once on the control socket; more wait in its queue
const MAX_CONNECTIONS: usize = 256;
/// Write timeout for one line of a task's stream (the iOS daemon's `TASK_STREAM_WRITE_TIMEOUT`)
const TASK_STREAM_WRITE_TIMEOUT: Duration = Duration::from_secs(30);
/// Bounded grace window for in-flight control connections to finish writing their reply on SIGTERM/SIGINT
const SHUTDOWN_CONN_DRAIN: Duration = Duration::from_secs(3);
/// A round asked for that couldn't take the device is asked for again after this, doubling up to
/// [`RETRY_ROUND_MAX`] (the iOS daemon's `retry_round_delay`)
const RETRY_ROUND: Duration = Duration::from_millis(200);
const RETRY_ROUND_MAX: Duration = Duration::from_secs(1);
/// Watching adb's device list: the first wait before connecting again, and the longest (the iOS daemon's `watch.rs`)
const WATCH_BACKOFF_MIN: Duration = Duration::from_secs(1);
const WATCH_BACKOFF_MAX: Duration = Duration::from_secs(30);
/// How long a watch must have lasted for the wait to start again from [`WATCH_BACKOFF_MIN`]: adb pushes the whole list
/// as soon as one connects, so an adb server that keeps restarting would otherwise be asked again every second
const WATCH_STABLE_AFTER: Duration = Duration::from_secs(10);

/// Runs the daemon until SIGTERM / SIGINT
pub async fn run(cfg: Config) -> anyhow::Result<()> {
    registry::check_instance(&cfg)?;
    // a named instance's lifecycle lock (in the data root), held for as long as it runs; then its registration read
    // again: `instance remove` holds the lock while it removes it
    let _named = match &cfg.instance {
        Some(name) => Some(instance_lock(&cfg.root, name, INSTANCE_WAIT).await?),
        None => None,
    };
    registry::check_still_registered(&cfg)?;
    // before anything is written in them (the device leases, the state, the logs); after the registration is checked,
    // so a daemon whose instance was removed doesn't make the data directory `instance remove --purge` deleted
    cfg.prepare_dirs()?;
    // before the socket: a daemon that can't read its selection doesn't start (it could take another device)
    let daemon = Daemon::try_new(cfg)?;
    let socket = daemon.cfg.socket.clone();
    if let Some(dir) = socket.parent()
        && !dir.exists()
    {
        // made here: this user's alone (a directory that was there, such as /tmp, is left as it is)
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    }
    // one daemon per socket, for as long as it runs: two started at once both found no one answering and bound in
    // turn, the second taking the socket from the first
    let _instance = single_instance(&socket, INSTANCE_WAIT).await?;
    if tokio::net::UnixStream::connect(&socket).await.is_ok() {
        bail!("{}", running(&socket));
    }
    let _ = std::fs::remove_file(&socket);
    // created 0600 from the start (the umask for the bind alone): set afterwards, others could connect in between
    let old = unsafe { libc::umask(0o077) };
    let bound = tokio::net::UnixListener::bind(&socket);
    unsafe { libc::umask(old) };
    let listener = bound?;
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600))?;
    }
    // up again: clients that waited for the restart connect now (`ictl_protocol::connect`)
    let _ = std::fs::remove_file(stopping_marker(&socket));
    let r = match stop_signal() {
        Ok(stop) => {
            serve(daemon, listener, stop).await;
            Ok(())
        }
        Err(e) => Err(e.into()),
    };
    let _ = std::fs::remove_file(&socket);
    r
}

/// Resolves at SIGTERM or SIGINT: what stops the daemon
fn stop_signal() -> std::io::Result<impl Future<Output = ()>> {
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    Ok(async move {
        tokio::select! {
            _ = term.recv() => {}
            _ = tokio::signal::ctrl_c() => {}
        }
    })
}

fn running(socket: &Path) -> String {
    ictl_l10n::trf!("已经有守护进程在运行（{}）", "A daemon is already running ({})", socket.display())
}

/// The instance `name`'s lifecycle lock ([`instance::try_lock`]), waited for up to `wait` (another daemon of it may be
/// stopping, or `instance remove` at work)
async fn instance_lock(root: &Path, name: &str, wait: Duration) -> anyhow::Result<ictl_fs::FileLock> {
    let deadline = Instant::now() + wait;
    loop {
        if let Some(lock) = instance::try_lock(root, name)? {
            return Ok(lock);
        }
        if Instant::now() >= deadline {
            bail!(
                "{}",
                ictl_l10n::trf!(
                    "实例 {name} 已经有守护进程在运行（或正在被移除）",
                    "The instance {name} has a daemon running already (or is being removed)"
                )
            );
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// The lock beside the socket (`ctl.lock`), held while the daemon runs; waits up to `wait` for another daemon that is
/// stopping, and gives up at once when one answers on the socket
async fn single_instance(socket: &Path, wait: Duration) -> anyhow::Result<ictl_fs::FileLock> {
    let path = socket.with_extension("lock");
    let mut file = ictl_fs::open_lock_file(&path, 0o600)?;
    let deadline = Instant::now() + wait;
    loop {
        match ictl_fs::FileLock::try_lock_exclusive_file(file) {
            Ok(lock) => return Ok(lock),
            Err((f, e)) if e.kind() == std::io::ErrorKind::WouldBlock => file = f,
            Err((_, e)) => return Err(anyhow::Error::new(e).context(path.display().to_string())),
        }
        if tokio::net::UnixStream::connect(socket).await.is_ok() || Instant::now() >= deadline {
            bail!("{}", running(socket));
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// Serves the control socket and supervises the device until `stop` resolves ([`stop_signal`]), then shuts down
async fn serve(daemon: Arc<Daemon>, listener: tokio::net::UnixListener, stop: impl Future<Output = ()>) {
    tokio::pin!(stop);
    tracing::info!("{}", ictl_l10n::log_tr!("安卓守护进程启动", "Android daemon started"));
    // only once the socket's lock is held: a daemon that doesn't start because another one runs would take the running
    // one's mark for an unclean exit
    let run_state = RunState::new(daemon.cfg.run_state_file());
    if let Some(incident) = run_state.on_startup(daemon.cfg.notify.any()) {
        report_abnormal_restart(&daemon, incident).await;
    }
    let watcher = tokio::spawn(watch_devices(daemon.cfg.adb.clone(), daemon.wake.clone(), Policy::default()));
    // a task's question nobody answered: told like the daemon's other alerts
    let unanswered = tokio::spawn(notify::tell_unanswered(Arc::downgrade(&daemon), daemon.tasks.unanswered()));
    let shutdown = CancellationToken::new();
    // one task per connection: a request waits for the device in its own task, the loop never blocks
    let mut conns = JoinSet::new();
    let mut tick = tokio::time::interval(core::TICK);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // the round running, and whether it was asked for (`Daemon::wake`)
    let mut ticking: Option<(JoinHandle<bool>, bool)> = None;
    // a round asked for while one was running starts once that one is done; one asked for that couldn't take the
    // device (a request held it) is asked for again shortly
    let mut woken = false;
    let mut retry: Option<tokio::time::Instant> = None;
    let mut retry_misses: u32 = 0;
    loop {
        if woken && ticking.is_none() {
            woken = false;
            retry = None;
            ticking = Some((tokio::spawn(daemon.clone().tick()), true));
        }
        tokio::select! {
            biased;
            () = &mut stop => break,
            r = async { (&mut ticking.as_mut().expect("guarded").0).await }, if ticking.is_some() => {
                let asked = ticking.take().is_some_and(|(_, asked)| asked);
                if let Err(e) = &r
                    && e.is_panic()
                {
                    tracing::warn!("supervision round panicked: {e}");
                }
                match r.unwrap_or(true) {
                    true => {
                        retry = None;
                        retry_misses = 0;
                    }
                    false if asked => {
                        retry_misses = retry_misses.saturating_add(1);
                        retry = Some(tokio::time::Instant::now() + retry_round_delay(retry_misses));
                    }
                    false => {}
                }
            }
            // the rounds before new clients: a stream of short connections mustn't starve the supervision
            _ = tick.tick() => {
                if ticking.is_none() {
                    ticking = Some((tokio::spawn(daemon.clone().tick()), false));
                }
            }
            () = daemon.wake.notified() => {
                woken = true;
                retry_misses = 0;
            }
            () = tokio::time::sleep_until(retry.unwrap_or_else(tokio::time::Instant::now)), if retry.is_some() => {
                retry = None;
                woken = true;
            }
            Some(res) = conns.join_next(), if !conns.is_empty() => log_join_error(res),
            // at most MAX_CONNECTIONS clients at once: more wait in the socket's queue
            r = listener.accept(), if conns.len() < MAX_CONNECTIONS => match r {
                Ok((stream, _)) => {
                    conns.spawn(serve_conn(daemon.clone(), stream, shutdown.clone()));
                }
                Err(e) => {
                    tracing::warn!("{}", ictl_l10n::log_trf!("控制接口 accept 失败：{e}", "Accepting on the control socket failed: {e}"));
                    // out of file descriptors, say: trying again at once would only spin
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            },
        }
    }
    // stopping: new clients are refused at once (instead of waiting in the queue for a reply that never comes), and
    // told by the marker that this is a restart, so they try again shortly (`ictl_protocol::connect`)
    let _ = std::fs::write(stopping_marker(&daemon.cfg.socket), b"");
    drop(listener);
    let _ = std::fs::remove_file(&daemon.cfg.socket);
    // the watch and the round end first (the round's adb requests are bounded, and it holds no input to finish)
    watcher.abort();
    let _ = watcher.await;
    unanswered.abort();
    let _ = unanswered.await;
    if let Some((t, _)) = ticking {
        t.abort();
        let _ = t.await;
    }
    // connections that already have a request get a short while to write their reply
    shutdown.cancel();
    let _ = tokio::time::timeout(SHUTDOWN_CONN_DRAIN, async {
        while let Some(res) = conns.join_next().await {
            log_join_error(res);
        }
    })
    .await;
    conns.shutdown().await;
    // the task logs written out before the process ends
    daemon.tasks.shutdown();
    // the alerts still being sent get a moment
    daemon.sends.drain(NOTIFY_DRAIN).await;
    run_state.mark_clean_shutdown();
}

/// The daemon before this one ended without shutting down cleanly (`incident`): logged, and told unless within the
/// cooldown, as the iOS daemon's `report_abnormal_restart`. No watchdog here: the only reason is an unexpected exit
async fn report_abnormal_restart(daemon: &Daemon, incident: AbnormalRestart) {
    let (pid, recent) = (incident.previous_pid, incident.recent);
    let note = match incident.suppressed_by_cooldown {
        Some(n) => ictl_l10n::log_trf!(
            "；通知在冷却期内已跳过（累计抑制 {n} 次）",
            "; notification suppressed during cooldown ({n} suppressed so far)"
        ),
        None => String::new(),
    };
    tracing::warn!(
        "{}",
        ictl_l10n::log_trf!(
            "检测到上次安卓守护进程（pid {pid}）未正常关闭（崩溃、被终止或断电）并已重启（近 1 小时异常重启 {recent} 次）{note}",
            "Detected previous Android daemon (pid {pid}) exited unexpectedly (crash, killed, or power loss) and restarted ({recent} abnormal restart(s) in the last hour){note}"
        )
    );
    if let Some(RestartAlert { recent, suppressed, .. }) = incident.alert {
        let mut g = daemon.inner.lock().await;
        g.alerts.push(Event::DaemonRestarted { recent, suppressed });
        daemon.flush_alerts(&mut g);
    }
}

fn retry_round_delay(misses: u32) -> Duration {
    let shift = misses.saturating_sub(1).min(3);
    RETRY_ROUND.saturating_mul(1u32 << shift).min(RETRY_ROUND_MAX)
}

/// How watching adb's device list connects again
#[derive(Debug, Clone, Copy)]
struct Policy {
    /// The longest starting to watch may take (a server that accepts and says nothing)
    connect_timeout: Duration,
    min_backoff: Duration,
    max_backoff: Duration,
    stable_after: Duration,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            connect_timeout: ADB_TIMEOUT,
            min_backoff: WATCH_BACKOFF_MIN,
            max_backoff: WATCH_BACKOFF_MAX,
            stable_after: WATCH_STABLE_AFTER,
        }
    }
}

/// The wait before watching again, doubling up to the policy's longest, as the iOS daemon's `watch.rs`
#[derive(Debug, Clone, Copy)]
struct Backoff {
    current: Duration,
    policy: Policy,
}

impl Backoff {
    fn new(policy: Policy) -> Self {
        Self { current: policy.min_backoff, policy }
    }

    /// The wait before the next try: from the shortest again after a watch that lasted (`connected_for`)
    fn next_delay(&mut self, connected_for: Option<Duration>) -> Duration {
        if connected_for.is_some_and(|d| d >= self.policy.stable_after) {
            self.current = self.policy.min_backoff;
        }
        let delay = self.current;
        self.current = self.current.saturating_mul(2).min(self.policy.max_backoff);
        delay
    }
}

/// Watches adb's device list (`host:track-devices-l`) and asks for a supervision round (`wake`) each time it changes,
/// so a device plugged in or out is seen at once rather than at the next [`core::TICK`]. When adb isn't running or the
/// watch ends, it connects again after a wait ([`Backoff`]); the rounds every [`core::TICK`] go on meanwhile
async fn watch_devices(adb: Adb, wake: Arc<Notify>, policy: Policy) {
    let mut backoff = Backoff::new(policy);
    loop {
        let mut connected_at = None;
        let res = async {
            let mut tracker = within(policy.connect_timeout, adb.track_devices()).await?;
            connected_at = Some(Instant::now());
            while let Some(list) = tracker.next().await {
                // a list that can't be read is a change too: the round reads the list again itself
                if let Err(e) = list {
                    tracing::debug!("adb's device list could not be read: {e}");
                }
                wake.notify_one();
            }
            Ok::<_, ictl_android::adb::AdbError>(())
        }
        .await;
        let delay = backoff.next_delay(connected_at.map(|t: Instant| t.elapsed()));
        match res {
            Ok(()) => tracing::debug!(
                "{}",
                ictl_l10n::log_trf!(
                    "adb 设备监视已结束，{} 秒后重连",
                    "Watching adb's devices ended, connecting again in {} s",
                    delay.as_secs()
                )
            ),
            Err(e) => tracing::debug!(
                "{}",
                ictl_l10n::log_trf!(
                    "adb 设备监视失败（{e}），{} 秒后重连",
                    "Watching adb's devices failed ({e}), connecting again in {} s",
                    delay.as_secs()
                )
            ),
        }
        tokio::time::sleep(delay).await;
    }
}

fn log_join_error(res: Result<(), tokio::task::JoinError>) {
    if let Err(e) = res
        && e.is_panic()
    {
        tracing::warn!("control connection panicked: {e}");
    }
}

async fn serve_conn(daemon: Arc<Daemon>, stream: tokio::net::UnixStream, shutdown: CancellationToken) {
    // the process on the other end: a task's agent may not control its task (`ictl_tasks::Tasks::handle`)
    let peer = stream.peer_cred().ok().and_then(|c| c.pid()).and_then(|p| u32::try_from(p).ok());
    let (r, mut w) = stream.into_split();
    let mut reader = BufReader::new(r);
    loop {
        let mut line = Vec::new();
        let read = {
            let mut limited = (&mut reader).take(MAX_REQUEST_LINE + 1);
            tokio::select! {
                biased;
                () = shutdown.cancelled() => break,
                r = tokio::time::timeout(CONN_IDLE_TIMEOUT, limited.read_until(b'\n', &mut line)) => match r {
                    Ok(r) => r,
                    Err(_) => break,
                },
            }
        };
        match read {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let queued_at = Instant::now();
        let too_long = line.len() as u64 > MAX_REQUEST_LINE;
        let resp = if too_long {
            Response::error(ictl_l10n::tr!("请求太长", "request too long"))
        } else {
            let parsed = parse_request(&line).map(|(r, cancel, mut ctx, lang)| {
                ctx.peer = peer;
                (r, cancel, ctx, lang)
            });
            // the snapshot stays available during maintenance (health probes too); everything else holds the lease
            let needs_lease = parsed.as_ref().is_ok_and(|(r, ..)| !matches!(r, Request::Daemon));
            let lease = needs_lease.then(|| daemon.cfg.maintenance_shared()).transpose();
            match (parsed, lease) {
                (_, Err(e)) => Response::error(e.to_string()),
                // streams until either side closes: the connection is the stream's from here on. An opened task's
                // connection is its lease, so the maintenance lease isn't held while it runs (an update would never
                // find the host idle); an update stops the daemon, which ends the stream
                (Ok((req @ (Request::TaskOpen { .. } | Request::TaskEvents { .. }), _, _, lang)), Ok(lease)) => {
                    drop(lease);
                    ictl_l10n::scope(
                        lang,
                        task_stream(&daemon, reader, w, req, peer, shutdown, TASK_STREAM_WRITE_TIMEOUT),
                    )
                    .await;
                    return;
                }
                // the agent's picture, the same way: a page watching for hours doesn't keep an update waiting. Served
                // before `handle`, as the iOS daemon serves it: no device lock, no task admission (an AI task's request
                // is refused there)
                (Ok((Request::MjpegStream, _, ctx, lang)), Ok(lease)) => {
                    drop(lease);
                    ictl_l10n::scope(lang, mjpeg::stream(&daemon, reader, w, ctx.expect_udid, ctx.task)).await;
                    return;
                }
                (Ok((req, false, ctx, lang)), Ok(_lease)) => {
                    ictl_l10n::scope(lang, daemon.handle(req, queued_at, ctx)).await
                }
                (Ok((req, true, mut ctx, lang)), Ok(_lease)) => {
                    // the caller going away (cancelled, timed out) is told to `handle`: still queued, it isn't done
                    let (gone_tx, gone_rx) = tokio::sync::oneshot::channel();
                    let mut gone_tx = Some(gone_tx);
                    ctx.gone = Some(gone_rx);
                    let handling = ictl_l10n::scope(lang, daemon.handle(req, queued_at, ctx));
                    tokio::pin!(handling);
                    let resp = loop {
                        tokio::select! {
                            r = &mut handling => break r,
                            () = wait_closed(&mut reader), if gone_tx.is_some() => {
                                let _ = gone_tx.take().map(|t| t.send(()));
                            }
                        }
                    };
                    if gone_tx.is_none() {
                        break;
                    }
                    resp
                }
                (Err(e), _) => Response::error(ictl_l10n::trf!("请求格式错误：{e}", "malformed request: {e}")),
            }
        };
        let mut out = serde_json::to_string(&resp).unwrap_or_default();
        out.push('\n');
        let wrote = tokio::time::timeout(CONN_WRITE_TIMEOUT, w.write_all(out.as_bytes())).await;
        if !matches!(wrote, Ok(Ok(()))) || too_long {
            break;
        }
    }
}

/// One request line, through [`RequestEnvelope`]: the request, whether it is dropped when its caller goes away
/// (`cancel_on_close`), what comes with it ([`CallCtx`], its `peer` filled in by the connection) and its language. No
/// language (an older client) means Chinese, which is what those clients expect and parse. `on_endpoint` only for the
/// requests that check it ([`dispatch::checks_endpoint`])
fn parse_request(line: &[u8]) -> serde_json::Result<(Request, bool, CallCtx, ictl_l10n::Lang)> {
    let env = RequestEnvelope::from_slice(line)?;
    if env.endpoint.is_some() && !dispatch::checks_endpoint(&env.request) {
        return Err(<serde_json::Error as serde::de::Error>::custom("this request does not support on_endpoint"));
    }
    let lang = env.meta.resolved_lang();
    Ok((
        env.request,
        env.meta.cancel_on_close,
        CallCtx {
            gone: None,
            expect_udid: env.meta.expect_udid,
            expect_endpoint: env.endpoint,
            expect_view: env.meta.expect_view,
            task: env.meta.task,
            task_step: env.meta.task_step,
            peer: None,
            background: env.meta.background,
            watched: env.meta.watched,
            low_bandwidth: env.meta.low_bandwidth,
        },
        lang,
    ))
}

/// Waits until the caller closes the connection (EOF or an error). A client that asks `cancel_on_close` sends one
/// request per connection and writes nothing more
async fn wait_closed<R: tokio::io::AsyncRead + Unpin>(reader: &mut R) {
    let mut buf = [0u8; 64];
    while let Ok(n) = reader.read(&mut buf).await
        && n > 0
    {}
}

/// A task being opened, counted while it is ([`ictl_protocol::DaemonSnapshot::task_opening`])
struct Opening<'a>(&'a AtomicUsize);

impl<'a> Opening<'a> {
    fn new(n: &'a AtomicUsize) -> Self {
        n.fetch_add(1, Ordering::SeqCst);
        Self(n)
    }
}

impl Drop for Opening<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

enum StreamSend {
    Sent,
    Disconnected,
    Shutdown,
}

async fn send_task_line<T: serde::Serialize>(
    w: &mut OwnedWriteHalf,
    v: &T,
    timeout: Duration,
    shutdown: &CancellationToken,
) -> StreamSend {
    if shutdown.is_cancelled() {
        return StreamSend::Shutdown;
    }
    let mut line = serde_json::to_string(v).unwrap_or_default();
    line.push('\n');
    tokio::select! {
        biased;
        () = shutdown.cancelled() => StreamSend::Shutdown,
        r = tokio::time::timeout(timeout, w.write_all(line.as_bytes())) => match r {
            Ok(Ok(())) => StreamSend::Sent,
            Ok(Err(_)) | Err(_) => StreamSend::Disconnected,
        },
    }
}

/// Serves [`Request::TaskOpen`] (the connection is the task's lease) or [`Request::TaskEvents`]: one answer line, then
/// the task's events, one JSON line each, until it ends or the client goes away. The iOS daemon's `task_stream`
/// (`ictl-daemon/src/lib.rs`), without what is iOS's alone (WDA bridges, the selection latch: a device switch is
/// refused while a task runs, and the task is opened under the device lock)
async fn task_stream(
    daemon: &Arc<Daemon>,
    mut reader: BufReader<OwnedReadHalf>,
    mut w: OwnedWriteHalf,
    req: Request,
    peer: Option<u32>,
    shutdown: CancellationToken,
    write_timeout: Duration,
) {
    // counted before the update intent is looked at, until the task is listed (or refused): an update that wrote
    // the intent waits for none being counted, then finds every task there is
    let opening = matches!(req, Request::TaskOpen { .. }).then(|| Opening::new(&daemon.task_opening));
    let found = match req {
        Request::TaskOpen { .. } if daemon.cfg.update_intent().exists() => Err(ictl_l10n::tr!(
            "正在准备升级，现在不开新任务；升级完再试",
            "An update is being prepared, so no new task is opened now; try again after it"
        )
        .to_owned()),
        Request::TaskOpen { title, owner, apps } => {
            daemon.open_task(&title, &owner, &apps, peer).await.map(|(t, opened)| (t, Some(opened)))
        }
        Request::TaskEvents { id } => daemon
            .tasks
            .get(&id)
            .map(|t| (t, None))
            .ok_or_else(|| ictl_l10n::tr!("没有这个任务", "No such task").to_owned()),
        _ => Err("not a task stream".to_owned()),
    };
    drop(opening);
    let (task, opened) = match found {
        Ok(f) => f,
        Err(m) => {
            let _ = send_task_line(&mut w, &Response::error(m), write_timeout, &shutdown).await;
            return;
        }
    };
    let lease = opened.is_some();
    let first = match &opened {
        Some(o) => serde_json::to_string(o).unwrap_or_default(),
        None => "streaming".into(),
    };
    let sub = task.subscribe().await;
    let mut ok = match send_task_line(&mut w, &Response::text(first), write_timeout, &shutdown).await {
        StreamSend::Sent => true,
        StreamSend::Disconnected => false,
        StreamSend::Shutdown => return,
    };
    if ok {
        for (_, e) in &sub.events {
            match send_task_line(&mut w, e, write_timeout, &shutdown).await {
                StreamSend::Sent => {}
                StreamSend::Disconnected => {
                    ok = false;
                    break;
                }
                StreamSend::Shutdown => return,
            }
        }
    }
    // the highest sequence number already sent: an overlap with `rx` is skipped, and a reader that fell behind
    // catches up by it even after the task's log hit its cap
    let mut last_seq = sub.snap_seq;
    let mut rx = sub.rx;
    if ok && !sub.ended {
        loop {
            tokio::select! {
                biased;
                // the daemon is stopping: the task isn't abandoned, the next start records it as interrupted
                () = shutdown.cancelled() => return,
                e = rx.recv() => match e {
                    Ok((seq, e)) => {
                        if seq <= last_seq {
                            continue;
                        }
                        last_seq = seq;
                        let done = e.event == "done";
                        match send_task_line(&mut w, &e, write_timeout, &shutdown).await {
                            StreamSend::Sent => {}
                            StreamSend::Disconnected => break,
                            StreamSend::Shutdown => return,
                        }
                        if done {
                            return;
                        }
                    }
                    // fell behind and missed some, maybe `done`: the log is read again and everything past
                    // `last_seq` sent
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        let again = task.subscribe().await;
                        for (seq, e) in &again.events {
                            if *seq <= last_seq {
                                continue;
                            }
                            last_seq = *seq;
                            match send_task_line(&mut w, e, write_timeout, &shutdown).await {
                                StreamSend::Sent => {}
                                StreamSend::Disconnected => {
                                    ok = false;
                                    break;
                                }
                                StreamSend::Shutdown => return,
                            }
                        }
                        last_seq = last_seq.max(again.snap_seq);
                        rx = again.rx;
                        if !ok {
                            break;
                        }
                        if again.ended {
                            return;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
                },
                () = wait_closed(&mut reader) => break,
            }
        }
    }
    // the opener went away before the task ended (never when the daemon itself is stopping)
    if lease && task.is_active() && !shutdown.is_cancelled() {
        task.abandon();
        tracing::info!(
            "{}",
            ictl_l10n::log_trf!(
                "任务 {} 的发起方断开，任务中断",
                "The opener of task {} went away; the task was interrupted",
                task.id()
            )
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake_adb::{FakeAdb, FakeEndpoint};

    fn fast() -> Policy {
        Policy {
            connect_timeout: Duration::from_millis(50),
            min_backoff: Duration::from_millis(20),
            max_backoff: Duration::from_millis(40),
            stable_after: Duration::from_secs(10),
        }
    }

    #[test]
    fn retry_round_delay_backs_off_and_caps() {
        assert_eq!(retry_round_delay(1), Duration::from_millis(200));
        assert_eq!(retry_round_delay(2), Duration::from_millis(400));
        assert_eq!(retry_round_delay(3), Duration::from_millis(800));
        assert_eq!(retry_round_delay(4), Duration::from_secs(1));
        assert_eq!(retry_round_delay(20), Duration::from_secs(1));
    }

    #[test]
    fn watch_backoff_doubles_caps_and_resets_after_stable_session() {
        let mut b = Backoff::new(Policy::default());
        assert_eq!(b.next_delay(None), Duration::from_secs(1));
        assert_eq!(b.next_delay(None), Duration::from_secs(2));
        assert_eq!(b.next_delay(None), Duration::from_secs(4));
        assert_eq!(b.next_delay(None), Duration::from_secs(8));
        // a short watch doesn't start again from the shortest wait
        assert_eq!(b.next_delay(Some(Duration::from_secs(9))), Duration::from_secs(16));
        assert_eq!(b.next_delay(None), Duration::from_secs(30));
        assert_eq!(b.next_delay(None), Duration::from_secs(30));
        assert_eq!(b.next_delay(Some(Duration::from_secs(10))), Duration::from_secs(1));
        assert_eq!(b.next_delay(None), Duration::from_secs(2));
    }

    /// Waits for `wake` up to 5 s
    async fn woken(wake: &Notify) {
        tokio::time::timeout(Duration::from_secs(5), wake.notified()).await.expect("woken");
    }

    #[tokio::test]
    async fn a_change_in_the_device_list_wakes_the_round() {
        let adb = FakeAdb::start(vec![]).await;
        let wake = Arc::new(Notify::new());
        let watcher = tokio::spawn(watch_devices(adb.adb(), wake.clone(), fast()));
        // the list as it is, when the watch starts
        woken(&wake).await;
        adb.set(vec![FakeEndpoint::device("emulator-5554", 1)]);
        woken(&wake).await;
        adb.set(vec![]);
        woken(&wake).await;
        watcher.abort();
        let _ = watcher.await;
        adb.finish().await;
    }

    #[tokio::test]
    async fn a_silent_adb_server_is_watched_again_after_a_wait() {
        let silent = FakeAdb::silent().await;
        let wake = Arc::new(Notify::new());
        let watcher = tokio::spawn(watch_devices(silent.adb(), wake.clone(), fast()));
        let deadline = Instant::now() + Duration::from_secs(5);
        while silent.connections() < 3 {
            assert!(Instant::now() < deadline, "tried {} times", silent.connections());
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        watcher.abort();
        let _ = watcher.await;
        silent.finish().await;
    }

    /// An adb server whose `tcp:7810` (the agent's picture) answers its `GET /` with the head of the picture and then
    /// holds the stream (a still screen between two frames) until the daemon lets go of it
    async fn picture_adb() -> (Adb, JoinHandle<()>) {
        async fn request(s: &mut tokio::net::TcpStream) -> String {
            let mut len = [0u8; 4];
            s.read_exact(&mut len).await.unwrap();
            let mut body = vec![0u8; usize::from_str_radix(std::str::from_utf8(&len).unwrap(), 16).unwrap()];
            s.read_exact(&mut body).await.unwrap();
            String::from_utf8(body).unwrap()
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let adb = Adb::new(listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.unwrap();
            assert_eq!(request(&mut s).await, "host:transport-id:1");
            s.write_all(b"OKAY").await.unwrap();
            assert_eq!(request(&mut s).await, "tcp:7810");
            s.write_all(b"OKAY").await.unwrap();
            let mut get = vec![0u8; b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n".len()];
            s.read_exact(&mut get).await.unwrap();
            s.write_all(b"HTTP/1.0 200 OK\r\n").await.unwrap();
            let _ = s.read_to_end(&mut Vec::new()).await;
        });
        (adb, task)
    }

    /// One request line on a connection of its own, served as the daemon serves one; the line answered
    async fn ask(d: &Arc<Daemon>, line: &str) -> (BufReader<tokio::net::UnixStream>, String) {
        let (mut ours, theirs) = tokio::net::UnixStream::pair().unwrap();
        tokio::spawn(serve_conn(d.clone(), theirs, CancellationToken::new()));
        ours.write_all(format!("{line}\n").as_bytes()).await.unwrap();
        let mut ours = BufReader::new(ours);
        let mut answer = String::new();
        tokio::time::timeout(Duration::from_secs(1), ours.read_line(&mut answer)).await.expect("answered").unwrap();
        (ours, answer)
    }

    /// The picture is relayed without the device lock: a request that takes it is answered meanwhile, at once
    #[tokio::test]
    async fn a_stream_holds_no_device_lock() {
        use crate::dispatch::tests as rigs;
        let (adb, agent) = picture_adb().await;
        let r = rigs::rig_on(Some(adb), Some(rigs::device()), ictl_protocol::DeviceState::Ready).await;
        let (mut stream, answer) = ask(&r.d, r#"{"op":"mjpeg_stream","lang":"en"}"#).await;
        assert_eq!(answer, "{\"kind\":\"text\",\"text\":\"streaming\"}\n");
        let mut head = [0u8; 17];
        tokio::time::timeout(Duration::from_secs(1), stream.read_exact(&mut head)).await.unwrap().unwrap();
        assert_eq!(&head, b"HTTP/1.0 200 OK\r\n");
        assert!(r.d.inner.try_lock().is_ok(), "the device lock is free while the picture streams");
        let (_, status) = ask(&r.d, r#"{"op":"status","lang":"en"}"#).await;
        match serde_json::from_str::<Response>(&status).unwrap() {
            Response::Text { text, .. } => assert!(text.starts_with("Daemon: "), "{text}"),
            other => panic!("not answered: {other:?}"),
        }
        // the page gone, the agent's side is let go of
        drop(stream);
        tokio::time::timeout(Duration::from_secs(2), agent).await.expect("the picture's stream closed").unwrap();
    }

    /// The words a restart alert has, for the daemon's own language and no device known
    fn restart_words(recent: u32, suppressed: u32) -> (String, String) {
        ictl_l10n::in_own_lang(|| Event::DaemonRestarted { recent, suppressed }.title_body("Android"))
    }

    /// A run that ended without its clean-stop mark is logged and told at the next start, and told again only after
    /// the cooldown (the ones in between counted in it); a run stopped through `serve`'s own shutdown leaves no mark,
    /// so the start after it tells nothing
    #[tokio::test]
    async fn abnormal_restart_is_told_once_per_cooldown_and_a_clean_stop_is_not() {
        use crate::dispatch::tests::{closed_slack, config};
        let logs = crate::tools::tests::unlock::capture();
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("android-run-state.json");
        let daemon = || Daemon::new(config(tmp.path()));
        let base = 1_000_000u64;
        assert!(RunState::new(file.clone()).on_startup_at(base, 1001, true).is_none(), "the first start");
        // 1001 went without stopping cleanly: told
        let d1 = daemon();
        let first = RunState::new(file.clone()).on_startup_at(base + 10, 1002, true).expect("an unclean exit");
        report_abnormal_restart(&d1, first).await;
        assert_eq!(*d1.told.lock().unwrap(), [restart_words(1, 0)]);
        assert!(logs.lock().unwrap().contains("pid 1001"), "logged: {}", logs.lock().unwrap());
        // 1002 too, a moment later: within the cooldown, logged alone
        let d2 = daemon();
        let storm = RunState::new(file.clone()).on_startup_at(base + 15, 1003, true).expect("an unclean exit");
        assert_eq!((storm.suppressed_by_cooldown, storm.alert.is_none()), (Some(1), true));
        report_abnormal_restart(&d2, storm).await;
        assert!(d2.told.lock().unwrap().is_empty(), "not told within the cooldown");
        assert!(logs.lock().unwrap().contains("pid 1002"), "still logged: {}", logs.lock().unwrap());
        // 1003 after the cooldown: told, with the one held back and the three in the hour
        let d3 = daemon();
        let after = base + 10 + ictl_notify::run_state::ALERT_COOLDOWN.as_secs();
        let later = RunState::new(file).on_startup_at(after, 1004, true).expect("an unclean exit");
        report_abnormal_restart(&d3, later).await;
        assert_eq!(*d3.told.lock().unwrap(), [restart_words(3, 1)]);

        // through `serve`: the run before left its mark, so this start tells it; its stop clears its own
        let tmp = tempfile::tempdir().unwrap();
        let mut cfg = config(tmp.path());
        cfg.notify.slack_webhook = Some(closed_slack());
        std::fs::create_dir_all(&cfg.data_dir).unwrap();
        let file = cfg.run_state_file();
        assert!(RunState::new(file.clone()).on_startup_at(base, 4242, true).is_none(), "the run before");
        let d = Daemon::new(cfg);
        let listener = tokio::net::UnixListener::bind(&d.cfg.socket).unwrap();
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let served = tokio::spawn(serve(d.clone(), listener, async {
            let _ = stopped.await;
        }));
        let deadline = Instant::now() + Duration::from_secs(5);
        while d.told.lock().unwrap().is_empty() {
            assert!(Instant::now() < deadline, "the restart wasn't told");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(*d.told.lock().unwrap(), [restart_words(1, 0)]);
        stop.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(5), served).await.expect("stopped").unwrap();
        assert!(
            RunState::new(file).on_startup_at(base + 60, 4343, true).is_none(),
            "a clean stop: nothing to tell at the next start"
        );
    }
}
