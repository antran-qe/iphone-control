//! The daemon on an emulator: it starts the UiAutomator2 agent, reports it ready, and starts it again when it is
//! stopped. Run by hand, never in CI:
//!
//! ```text
//! ICTL_ANDROID_SERIAL=emulator-5554 \
//! ICTL_U2_SERVER_APK=<appium-uiautomator2-server-v10.6.6.apk> \
//! ICTL_U2_TEST_APK=<appium-uiautomator2-server-debug-androidTest.apk> \
//!     cargo test -p ictl-android-daemon --test emulator -- --ignored --nocapture
//! ```
//!
//! Other devices may be connected to the same adb server (a real phone). The daemon reaches adb only through a proxy
//! in this test that lists the emulator alone and refuses to reach any other serial, and it is pinned to the emulator
//! (`IPHONE_UDID`): nothing is ever sent to another device.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ictl_android::adb::Adb;
use ictl_android::agent::{SERVER_PACKAGE, TEST_PACKAGE};
use ictl_android::identity;
use ictl_android_daemon::Config;
use ictl_protocol::{Data, Request, Response};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

fn var(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("{name} is not set: see the module docs"))
}

// ------------------------------------------------------------------ an adb server that shows one emulator

/// One request of adb's smart socket protocol: 4 hex digits of length, then the text
async fn read_request(s: &mut TcpStream) -> std::io::Result<String> {
    let mut len = [0u8; 4];
    s.read_exact(&mut len).await?;
    let len = usize::from_str_radix(std::str::from_utf8(&len).unwrap_or("x"), 16).map_err(std::io::Error::other)?;
    let mut body = vec![0u8; len];
    s.read_exact(&mut body).await?;
    String::from_utf8(body).map_err(std::io::Error::other)
}

fn block(data: &str) -> Vec<u8> {
    format!("{:04x}{data}", data.len()).into_bytes()
}

/// Of a device list, the lines of `serial` alone
fn only(list: &str, serial: &str) -> String {
    list.lines().filter(|l| l.split_whitespace().next() == Some(serial)).map(|l| format!("{l}\n")).collect()
}

/// One length-prefixed block of the real server's answer
async fn read_block(s: &mut TcpStream) -> std::io::Result<String> {
    read_request(s).await
}

async fn proxied(mut client: TcpStream, real: SocketAddr, serial: String) -> std::io::Result<()> {
    let req = read_request(&mut client).await?;
    let refuse = |msg: String| [b"FAIL".to_vec(), block(&msg)].concat();
    match req.as_str() {
        "host:devices-l" | "host:track-devices-l" => {
            let mut server = TcpStream::connect(real).await?;
            server.write_all(&block(&req)).await?;
            let mut status = [0u8; 4];
            server.read_exact(&mut status).await?;
            if &status != b"OKAY" {
                let msg = read_block(&mut server).await.unwrap_or_default();
                return client.write_all(&refuse(msg)).await;
            }
            let first = only(&read_block(&mut server).await?, &serial);
            client.write_all(&[b"OKAY".to_vec(), block(&first)].concat()).await?;
            if req == "host:devices-l" {
                return Ok(());
            }
            let mut buf = [0u8; 64];
            loop {
                tokio::select! {
                    r = client.read(&mut buf) => if !matches!(r, Ok(n) if n > 0) { return Ok(()) },
                    list = read_block(&mut server) => client.write_all(&block(&only(&list?, &serial))).await?,
                }
            }
        }
        _ => match req.strip_prefix("host:transport:") {
            Some(s) if s == serial => {
                let mut server = TcpStream::connect(real).await?;
                server.write_all(&block(&req)).await?;
                tokio::io::copy_bidirectional(&mut client, &mut server).await.map(|_| ())
            }
            Some(s) => client.write_all(&refuse(format!("device '{s}' not found"))).await,
            None => client.write_all(&refuse(format!("not served by the test's proxy: {req}"))).await,
        },
    }
}

/// A local adb server that shows `serial` alone, in front of the real one at `real`
async fn proxy(real: SocketAddr, serial: &str) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let serial = serial.to_owned();
    tokio::spawn(async move {
        while let Ok((client, _)) = listener.accept().await {
            tokio::spawn(proxied(client, real, serial.clone()));
        }
    });
    addr
}

/// The real adb server's address (`ANDROID_ADB_SERVER_PORT`, else 5037)
fn real_adb() -> SocketAddr {
    let port = std::env::var("ANDROID_ADB_SERVER_PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(5037);
    SocketAddr::from(([127, 0, 0, 1], port))
}

// ------------------------------------------------------------------ the daemon

fn config(dir: &Path, adb: Adb, device: String) -> Config {
    let data = dir.join("data");
    Config {
        data_dir: data.clone(),
        root: data,
        instance: None,
        instance_id: ictl_protocol::instance::DEFAULT_ID.into(),
        registry: dir.join("instances"),
        socket: dir.join("run").join("ctl.sock"),
        device: Some(device),
        agent_apks: (PathBuf::from(var("ICTL_U2_SERVER_APK")), PathBuf::from(var("ICTL_U2_TEST_APK"))),
        offline_alert: Duration::from_secs(600),
        maintenance_dir: Some(dir.join("maintenance")),
        adb,
    }
}

/// Whether the daemon says the agent is ready (`Request::Status`)
async fn agent_ready(socket: &Path) -> bool {
    let r = ictl_protocol::call(socket, &Request::Status, Some(Duration::from_secs(10))).await;
    matches!(r, Ok(Response::Text { data: Some(Data::Status(s)), .. }) if s.wda_ready)
}

/// Asks every 250 ms, for up to `max`, until `ready` is `want`; how long that took
async fn until(socket: &Path, want: bool, max: Duration) -> Option<Duration> {
    let started = Instant::now();
    while started.elapsed() < max {
        if agent_ready(socket).await == want {
            return Some(started.elapsed());
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    None
}

async fn force_stop(adb: &Adb, serial: &str, package: &str) {
    let out = adb.shell(serial, &format!("am force-stop {package}"), Duration::from_secs(15)).await.unwrap();
    assert_eq!(out.code, 0, "am force-stop {package}");
}

/// The daemon pinned to the emulator gets its agent ready within 60 s; stopped, the agent is started again and ready
/// within 60 s
#[tokio::test]
#[ignore = "needs an emulator: see the module docs"]
async fn daemon_gets_ready_on_emulator() {
    let serial = var("ICTL_ANDROID_SERIAL");
    assert!(serial.starts_with("emulator-"), "an emulator only, not {serial}");
    let real = Adb::new(real_adb());
    let props = real.getprops(&serial).await.unwrap();
    let id = identity::device_id(&props, &serial).unwrap();
    assert!(id.to_string().starts_with("emulator:"), "{id}");

    let dir = tempfile::tempdir().unwrap();
    let cfg = config(dir.path(), Adb::new(proxy(real_adb(), &serial).await), id.to_string());
    let socket = cfg.socket.clone();
    let daemon = tokio::spawn(ictl_android_daemon::run(cfg));

    let first = until(&socket, true, Duration::from_secs(60)).await;
    eprintln!("ready after {first:?}");
    assert!(first.is_some(), "the agent wasn't ready within 60 s");

    force_stop(&real, &serial, SERVER_PACKAGE).await;
    let stopped = Instant::now();
    let down = until(&socket, false, Duration::from_secs(60)).await;
    let again = until(&socket, true, Duration::from_secs(60)).await;
    eprintln!("seen not ready after {down:?}, ready again {:?} after the stop", stopped.elapsed());
    assert!(down.is_some(), "the stop was never seen");
    assert!(again.is_some() && stopped.elapsed() <= Duration::from_secs(60), "not ready again within 60 s");

    daemon.abort();
    let _ = daemon.await;
    // the emulator as it was: no agent running
    for package in [TEST_PACKAGE, SERVER_PACKAGE] {
        force_stop(&real, &serial, package).await;
    }
}
