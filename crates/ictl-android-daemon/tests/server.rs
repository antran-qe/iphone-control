//! The control socket, served in this process on a temporary directory: no device, no adb server, nothing of the
//! host's (the maintenance lease is taken in the temporary directory, adb points at a closed local port).

use std::path::{Path, PathBuf};
use std::time::Duration;

use ictl_android_daemon::Config;
use ictl_protocol::{DaemonSnapshot, Data, Request, Response};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

const WAIT: Duration = Duration::from_secs(5);

/// A local port nothing listens on: adb requests fail at once instead of reaching a real adb server
fn closed_port() -> std::net::SocketAddr {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    l.local_addr().unwrap()
}

fn config(dir: &Path) -> Config {
    let data = dir.join("data");
    Config {
        data_dir: data.clone(),
        root: data,
        instance: None,
        instance_id: ictl_protocol::instance::DEFAULT_ID.into(),
        registry: dir.join("instances"),
        socket: dir.join("run").join("ctl.sock"),
        device: None,
        agent_apks: (dir.join("server.apk"), dir.join("test.apk")),
        offline_alert: Duration::from_secs(600),
        maintenance_dir: Some(dir.join("maintenance")),
        adb: ictl_android::adb::Adb::new(closed_port()),
    }
}

struct Running {
    _dir: tempfile::TempDir,
    cfg: Config,
    task: tokio::task::JoinHandle<anyhow::Result<()>>,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn call(socket: &Path, req: &Request) -> std::io::Result<Response> {
    ictl_l10n::scope(ictl_l10n::Lang::En, ictl_protocol::call(socket, req, Some(WAIT))).await
}

/// A daemon serving a fresh temporary directory, once it answers
async fn start() -> Running {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(dir.path());
    let task = tokio::spawn(ictl_android_daemon::run(cfg.clone()));
    let deadline = tokio::time::Instant::now() + WAIT;
    loop {
        if call(&cfg.socket, &Request::Daemon).await.is_ok() {
            break;
        }
        assert!(!task.is_finished(), "the daemon stopped: {:?}", task.await);
        assert!(tokio::time::Instant::now() < deadline, "the daemon didn't answer within {WAIT:?}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    Running { _dir: dir, cfg, task }
}

fn snapshot(r: Response) -> DaemonSnapshot {
    match r {
        Response::Text { text, .. } => serde_json::from_str(&text).unwrap_or_else(|e| panic!("{e}: {text}")),
        other => panic!("not a snapshot: {other:?}"),
    }
}

fn socket_of(r: &Running) -> PathBuf {
    r.cfg.socket.clone()
}

#[tokio::test]
async fn daemon_request_returns_snapshot() {
    let d = start().await;
    let s = snapshot(call(&socket_of(&d), &Request::Daemon).await.unwrap());
    assert_eq!(s.version.as_deref(), Some(env!("CARGO_PKG_VERSION")));
    assert_eq!(s.pid, Some(std::process::id()));
    assert_eq!(s.maintenance, Some(false));
    assert_eq!(s.task_opening, 0);
    assert_eq!(s.state, ictl_protocol::DeviceState::Absent);
    let id = s.instance.expect("instance identity");
    assert_eq!(id.name, "default");
    assert_eq!(id.id, ictl_protocol::instance::DEFAULT_ID);
    assert_eq!(id.data_dir, d.cfg.data_dir);
    assert_eq!(id.root, d.cfg.root);
    assert_eq!(id.registry, d.cfg.registry);
    assert_eq!(id.socket, d.cfg.socket);
    assert!(!id.boot_id.is_empty());
}

#[tokio::test]
async fn socket_is_private() {
    use std::os::unix::fs::PermissionsExt;
    let d = start().await;
    let mode = std::fs::metadata(socket_of(&d)).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600, "{mode:o}");
}

#[tokio::test]
async fn second_daemon_on_same_socket_is_refused() {
    let d = start().await;
    let second = ictl_l10n::scope(ictl_l10n::Lang::En, ictl_android_daemon::run(d.cfg.clone()));
    let r = tokio::time::timeout(WAIT, second).await.expect("the second daemon gave up at once");
    let e = r.expect_err("a second daemon on the same socket started");
    assert!(e.to_string().contains("A daemon is already running"), "{e}");
    // the first one still serves
    snapshot(call(&socket_of(&d), &Request::Daemon).await.unwrap());
}

#[tokio::test]
async fn oversized_line_is_rejected_without_crash() {
    let d = start().await;
    let stream = tokio::net::UnixStream::connect(socket_of(&d)).await.unwrap();
    let (r, mut w) = stream.into_split();
    // written alongside: the daemon stops reading past its limit, so the rest of the line can't all go out
    let writer = tokio::spawn(async move {
        let mut line = vec![b'a'; 2 * 1024 * 1024];
        line.push(b'\n');
        let _ = w.write_all(&line).await;
    });
    let mut reply = String::new();
    tokio::time::timeout(WAIT, BufReader::new(r).read_line(&mut reply)).await.unwrap().unwrap();
    match serde_json::from_str::<Response>(&reply).unwrap() {
        // not parsed, so in the daemon's own language
        Response::Error { message, .. } => {
            assert!(["request too long", "请求太长"].contains(&message.as_str()), "{message}")
        }
        other => panic!("an oversized line was answered: {other:?}"),
    }
    let _ = writer.await;
    snapshot(call(&socket_of(&d), &Request::Daemon).await.unwrap());
}

#[tokio::test]
async fn status_without_device_says_absent() {
    let d = start().await;
    match call(&socket_of(&d), &Request::Status).await.unwrap() {
        Response::Text { text, data, .. } => {
            assert!(text.starts_with("Daemon: "), "{text}");
            match data {
                Some(Data::Status(s)) => assert!(!s.wda_ready),
                other => panic!("no status data: {other:?}"),
            }
        }
        other => panic!("{other:?}"),
    }
}

/// A request this daemon doesn't serve yet is answered with an error, never left without a reply
#[tokio::test]
async fn unserved_request_is_an_error() {
    let d = start().await;
    let r = call(&socket_of(&d), &Request::AlertCheck).await.unwrap();
    assert!(matches!(r, Response::Error { .. }), "{r:?}");
}

/// While an update holds the maintenance lease, device requests are refused and the snapshot says so
#[tokio::test]
async fn maintenance_refuses_device_requests_not_the_snapshot() {
    let d = start().await;
    let dir = d.cfg.maintenance_dir.clone().unwrap();
    let _update = ictl_fs::FileLock::try_lock_exclusive(&dir.join("maintenance.lock")).unwrap();
    let r = call(&socket_of(&d), &Request::Status).await.unwrap();
    assert!(matches!(r, Response::Error { .. }), "{r:?}");
    let s = snapshot(call(&socket_of(&d), &Request::Daemon).await.unwrap());
    assert_eq!(s.maintenance, Some(true));
}
