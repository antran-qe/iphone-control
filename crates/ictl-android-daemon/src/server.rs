//! The control socket: one JSON request per line, one JSON response per line, the same protocol and limits as the
//! iOS daemon (`ictl-daemon/src/lib.rs`).

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::bail;
use ictl_protocol::{Request, RequestEnvelope, Response, instance, stopping_marker};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use crate::{Config, Daemon, registry};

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
    let socket = cfg.socket.clone();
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
    let r = serve(Daemon::new(cfg), listener).await;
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
    let shutdown = CancellationToken::new();
    // one task per connection: a request waits for the device in its own task, the loop never blocks
    let mut conns = JoinSet::new();
    loop {
        tokio::select! {
            biased;
            _ = term.recv() => break,
            _ = tokio::signal::ctrl_c() => break,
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
