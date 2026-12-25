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
        anchor: None,
        socket: dir.join("run").join("ctl.sock"),
        device: None,
        agent_apks: (dir.join("server.apk"), dir.join("test.apk")),
        agent_source: ictl_android_daemon::config::ApkSource::DataDir,
        offline_alert: Duration::from_secs(600),
        wifi_handoff: Duration::from_secs(30),
        notify: ictl_notify::NotifyConfig::default(),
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
    start_with(dir, cfg).await
}

/// A daemon started from `cfg` (in `dir`), once it answers
async fn start_with(dir: tempfile::TempDir, cfg: Config) -> Running {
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
    assert_eq!(s.platform(), ictl_protocol::platform::Platform::Android);
    let id = s.instance.expect("instance identity");
    assert_eq!(id.name, "default");
    assert_eq!(id.id, ictl_protocol::instance::DEFAULT_ID);
    assert_eq!(id.data_dir, d.cfg.data_dir);
    assert_eq!(id.root, d.cfg.root);
    assert_eq!(id.registry, d.cfg.registry.with_file_name("instances-android"), "the registry of this daemon");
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

/// One raw request line, and the line answered
async fn raw(socket: &Path, line: &str) -> Response {
    let stream = tokio::net::UnixStream::connect(socket).await.unwrap();
    let (r, mut w) = stream.into_split();
    w.write_all(format!("{line}\n").as_bytes()).await.unwrap();
    let mut reply = String::new();
    tokio::time::timeout(WAIT, BufReader::new(r).read_line(&mut reply)).await.unwrap().unwrap();
    serde_json::from_str(&reply).unwrap_or_else(|e| panic!("{e}: {reply}"))
}

fn error_text(r: Response) -> String {
    match r {
        Response::Error { message, .. } => message,
        other => panic!("not an error: {other:?}"),
    }
}

/// A task is opened on its own connection, on the device controlled: without one, it is refused there
#[tokio::test]
async fn a_task_needs_a_device() {
    let d = start().await;
    let open = Request::TaskOpen { title: "t".into(), owner: "o".into(), apps: Vec::new() };
    let r = call(&socket_of(&d), &open).await.unwrap();
    assert_eq!(error_text(r), "No device is being controlled, so a task can't be opened");
    let r = call(&socket_of(&d), &Request::TaskEvents { id: "nope".into() }).await.unwrap();
    assert_eq!(error_text(r), "No such task");
    let s = snapshot(call(&socket_of(&d), &Request::Daemon).await.unwrap());
    assert_eq!(s.task_opening, 0);
    assert_eq!(s.endpoint_id, None, "no device, no connection to it");
}

/// `on_endpoint` only for the requests that check it; without a device no endpoint is the one
#[tokio::test]
async fn on_endpoint_is_checked() {
    let d = start().await;
    let r =
        raw(&socket_of(&d), r#"{"op":"on_endpoint","endpoint":"e","request":{"op":"task_list"},"lang":"en"}"#).await;
    assert_eq!(error_text(r), "malformed request: this request does not support on_endpoint");
    let r = raw(&socket_of(&d), r#"{"op":"on_endpoint","endpoint":"e","request":{"op":"status"},"lang":"en"}"#).await;
    assert_eq!(error_text(r), "The connection changed; observe the screen again");
}

/// While an update holds the maintenance lease, device requests are refused and the snapshot says so
#[tokio::test]
async fn maintenance_refuses_device_requests_not_the_snapshot() {
    let d = start().await;
    let dir = d.cfg.maintenance_dir.clone().unwrap();
    // taken between two supervision rounds (each holds the shared lease while it runs)
    let deadline = std::time::Instant::now() + WAIT;
    let _update = loop {
        match ictl_fs::FileLock::try_lock_exclusive(&dir.join("maintenance.lock")) {
            Ok(lock) => break lock,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock && std::time::Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            Err(e) => panic!("{e}"),
        }
    };
    let r = call(&socket_of(&d), &Request::Status).await.unwrap();
    assert!(matches!(r, Response::Error { .. }), "{r:?}");
    let s = snapshot(call(&socket_of(&d), &Request::Daemon).await.unwrap());
    assert_eq!(s.maintenance, Some(true));
}

/// Nothing of the data root is there: the daemon makes what it writes in, private, before anything is written
#[tokio::test]
async fn a_fresh_root_gets_its_private_directories() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = config(dir.path());
    cfg.root = dir.path().join("a/b/root");
    cfg.data_dir = cfg.root.clone();
    let d = start_with(dir, cfg).await;
    for p in [d.cfg.root.clone(), d.cfg.logs_dir(), d.cfg.devices_dir()] {
        let mode = std::fs::metadata(&p).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700, "{p:?}: {mode:o}");
    }
}

fn named(dir: &Path, name: &str) -> Config {
    let mut cfg = config(dir);
    cfg.instance = Some(name.into());
    cfg.instance_id = "3f2a".into();
    cfg.data_dir = cfg.root.join("instances-android").join(name);
    cfg.socket = dir.join("run").join(format!("{name}.sock"));
    cfg.device = Some("emulator:Pixel_9a_automation".into());
    cfg
}

async fn refused(cfg: Config) -> String {
    let r = tokio::time::timeout(WAIT, ictl_l10n::scope(ictl_l10n::Lang::En, ictl_android_daemon::run(cfg))).await;
    r.expect("the daemon neither started nor refused").expect_err("the daemon started").to_string()
}

#[tokio::test]
async fn a_named_instance_without_its_device_or_id_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let mut no_device = named(dir.path(), "a");
    no_device.device = None;
    let mut no_id = named(dir.path(), "a");
    no_id.instance_id = String::new();
    for cfg in [no_device, no_id] {
        let e = refused(cfg).await;
        assert!(e.starts_with("The instance a has no IPHONE_UDID or IPHONE_CONTROL_INSTANCE_ID"), "{e}");
    }
}

fn register(dir: &Path, cfg: &Config, id: &str) {
    use ictl_protocol::instance::{Managed, Registered, render, write_file};
    let r = Registered {
        name: cfg.instance_name().into(),
        managed: Managed {
            socket: cfg.socket.clone(),
            data_dir: cfg.data_dir.clone(),
            udid: cfg.device.clone().unwrap(),
            port: 8801,
            id: id.into(),
        },
        settings: vec![],
    };
    let android = dir.join("instances-android");
    std::fs::create_dir_all(&android).unwrap();
    write_file(&android, &format!("{}.env", r.name), render(&r).unwrap().as_bytes()).unwrap();
}

#[tokio::test]
async fn a_named_instance_that_is_not_registered_is_refused_and_leaves_no_data_directory() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = named(dir.path(), "a");
    let e = refused(cfg.clone()).await;
    assert!(e.starts_with("The instance a's registration isn't the one this process started from"), "{e}");
    assert!(!cfg.data_dir.exists(), "made for an instance that is not registered");
    // registered again under another id: still not the registration it started from
    register(dir.path(), &cfg, "another-id");
    let e = refused(cfg.clone()).await;
    assert!(e.starts_with("The instance a's registration isn't the one"), "{e}");
}

#[tokio::test]
async fn a_registered_named_instance_starts_and_holds_its_lifecycle_lock() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = named(dir.path(), "a");
    register(dir.path(), &cfg, &cfg.instance_id);
    let d = start_with(dir, cfg).await;
    let s = snapshot(call(&socket_of(&d), &Request::Daemon).await.unwrap());
    let id = s.instance.expect("instance identity");
    assert_eq!((id.name.as_str(), id.id.as_str()), ("a", "3f2a"));
    assert!(ictl_protocol::instance::try_lock(&d.cfg.root, "a").unwrap().is_none(), "the lock is held");
}

/// A saved selection that can't be read: the daemon doesn't start (in automatic mode it could take another device)
#[tokio::test]
async fn an_unreadable_selection_refuses_to_start() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(dir.path());
    std::fs::create_dir_all(&cfg.data_dir).unwrap();
    std::fs::write(cfg.state_file(), "{\"selected\": ").unwrap();
    let run = ictl_l10n::scope(ictl_l10n::Lang::En, ictl_android_daemon::run(cfg.clone()));
    let e = tokio::time::timeout(WAIT, run).await.expect("ends at once").unwrap_err().to_string();
    assert!(e.starts_with("The saved device selection ("), "{e}");
    assert!(!cfg.socket.exists(), "not served");
}

#[tokio::test]
async fn a_daemon_started_from_another_settings_directory_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = config(dir.path());
    cfg.anchor = Some(ictl_protocol::instance::Anchor {
        registry: dir.path().join("elsewhere/instances"),
        root: cfg.root.clone(),
    });
    let e = refused(cfg.clone()).await;
    assert!(e.starts_with("The instances are registered in "), "{e}");
    assert!(!cfg.devices_dir().exists(), "nothing is made before the anchor is checked");
}
