//! The control socket: one JSON request per line, one JSON response per line, the same protocol and limits as the
//! iOS daemon (`ictl-daemon/src/lib.rs`).

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::bail;
use ictl_android::adb::Adb;
use ictl_protocol::{Request, RequestEnvelope, Response, instance, stopping_marker};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::sync::Notify;
use tokio::task::{JoinHandle, JoinSet};
use tokio_util::sync::CancellationToken;

use crate::devices::{ADB_TIMEOUT, within};
use crate::{Config, Daemon, core, registry};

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
    let r = serve(daemon, listener).await;
    let _ = std::fs::remove_file(&socket);
    r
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

async fn serve(daemon: Arc<Daemon>, listener: tokio::net::UnixListener) -> anyhow::Result<()> {
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    tracing::info!("{}", ictl_l10n::log_tr!("安卓守护进程启动", "Android daemon started"));
    let watcher = tokio::spawn(watch_devices(daemon.cfg.adb.clone(), daemon.wake.clone(), Policy::default()));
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
            _ = term.recv() => break,
            _ = tokio::signal::ctrl_c() => break,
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
    Ok(())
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
        let too_long = line.len() as u64 > MAX_REQUEST_LINE;
        let resp = if too_long {
            Response::error(ictl_l10n::tr!("请求太长", "request too long"))
        } else {
            match parse_request(&line) {
                Err(e) => Response::error(ictl_l10n::trf!("请求格式错误：{e}", "malformed request: {e}")),
                Ok((req, lang)) => ictl_l10n::scope(lang, answer(&daemon, req)).await,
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

/// One request, under the maintenance lease unless it only asks for the snapshot (which stays available during
/// maintenance, for health probes too)
async fn answer(daemon: &Arc<Daemon>, req: Request) -> Response {
    if matches!(req, Request::Daemon) {
        return daemon.handle(req).await;
    }
    match daemon.cfg.maintenance_shared() {
        Ok(_lease) => daemon.handle(req).await,
        Err(e) => Response::error(e.to_string()),
    }
}

/// One request line, through [`RequestEnvelope`]. No language (an older client) means Chinese, which is what those
/// clients expect and parse
fn parse_request(line: &[u8]) -> serde_json::Result<(Request, ictl_l10n::Lang)> {
    let env = RequestEnvelope::from_slice(line)?;
    Ok((env.request, env.meta.resolved_lang()))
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
}
