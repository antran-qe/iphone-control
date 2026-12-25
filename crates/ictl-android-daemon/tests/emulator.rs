//! The daemon on an emulator: it starts the UiAutomator2 agent, reports it ready, starts it again when it is stopped,
//! and serves every tool end to end, directly and through the MCP server. Run by hand, never in CI:
//!
//! ```text
//! cargo build -p iphone-control     # for mcp_on_emulator: the MCP server is that binary
//! ICTL_ANDROID_SERIAL=emulator-5554 \
//! ICTL_U2_SERVER_APK=<appium-uiautomator2-server-v10.6.6.apk> \
//! ICTL_U2_TEST_APK=<appium-uiautomator2-server-debug-androidTest.apk> \
//!     cargo test -p ictl-android-daemon --test emulator -- --ignored --nocapture --test-threads=1
//! ```
//!
//! `mcp_on_emulator` runs `target/debug/iphone-control`, or the binary `ICTL_TEST_CLI_BIN` names. `carries_on_emulator`
//! locks the screen only with `ICTL_TEST_LOCK=1`, for an emulator without a screen lock. The tests take the emulator
//! one at a time. The emulator's language may be any: the tests find Settings' search bar by its words in
//! English or Spanish, and leave the emulator at the home screen with the agent installed and running.
//!
//! Other devices may be connected to the same adb server (a real phone). The daemon reaches adb only through a proxy
//! in this test that lists the emulator alone and refuses to reach any other serial or adb transport id, and it is
//! pinned to the emulator (`IPHONE_UDID`): nothing is ever sent to another device.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use ictl_android::adb::Adb;
use ictl_android::agent::{SERVER_PACKAGE, TEST_PACKAGE};
use ictl_android::identity;
use ictl_android_daemon::Config;
use ictl_protocol::{Data, ElementData, Request, Response, ScrollCollect};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

fn var(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("{name} is not set: see the module docs"))
}

/// One test on the emulator at a time: each runs its own daemon, and one stops the agent
static EMULATOR: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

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
        _ => {
            let reach = if let Some(s) = req.strip_prefix("host:transport:") {
                if s == serial { Ok(()) } else { Err(format!("device '{s}' not found")) }
            } else if let Some(id) = req.strip_prefix("host:transport-id:") {
                // the emulator's transport now, and no other
                let now = transport_of(real, &serial).await?;
                if now.as_deref() == Some(id) { Ok(()) } else { Err(format!("no device with transport id '{id}'")) }
            } else {
                Err(format!("not served by the test's proxy: {req}"))
            };
            match reach {
                Ok(()) => {
                    let mut server = TcpStream::connect(real).await?;
                    server.write_all(&block(&req)).await?;
                    tokio::io::copy_bidirectional(&mut client, &mut server).await.map(|_| ())
                }
                Err(msg) => client.write_all(&refuse(msg)).await,
            }
        }
    }
}

/// The adb transport id `serial` is listed on by the real server now; `None` when it isn't listed
async fn transport_of(real: SocketAddr, serial: &str) -> std::io::Result<Option<String>> {
    let mut server = TcpStream::connect(real).await?;
    server.write_all(&block("host:devices-l")).await?;
    let mut status = [0u8; 4];
    server.read_exact(&mut status).await?;
    if &status != b"OKAY" {
        return Ok(None);
    }
    let list = only(&read_block(&mut server).await?, serial);
    Ok(list.split_whitespace().find_map(|f| f.strip_prefix("transport_id:")).map(str::to_owned))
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
        anchor: None,
        socket: dir.join("run").join("ctl.sock"),
        device: Some(device),
        agent_apks: (PathBuf::from(var("ICTL_U2_SERVER_APK")), PathBuf::from(var("ICTL_U2_TEST_APK"))),
        agent_source: ictl_android_daemon::config::ApkSource::Env,
        offline_alert: Duration::from_secs(600),
        wifi_handoff: Duration::from_secs(30),
        notify: ictl_notify::NotifyConfig::default(),
        maintenance_dir: Some(dir.join("maintenance")),
        adb,
    }
}

/// A daemon pinned to the emulator, reaching adb through [`proxy`]
struct OnEmulator {
    _dir: tempfile::TempDir,
    socket: PathBuf,
    /// The real adb server, for the emulator alone: what the test itself sends there
    real: Adb,
    serial: String,
    /// The emulator's device id (`emulator:<avd>`)
    id: String,
    daemon: tokio::task::JoinHandle<anyhow::Result<()>>,
}

impl OnEmulator {
    async fn start() -> Self {
        let serial = var("ICTL_ANDROID_SERIAL");
        assert!(serial.starts_with("emulator-"), "an emulator only, not {serial}");
        let real = Adb::new(real_adb());
        // a loaded emulator may not answer within adb's limit: asked again
        let mut props = real.getprops(&serial).await;
        for _ in 0..3 {
            if props.is_ok() {
                break;
            }
            props = real.getprops(&serial).await;
        }
        let props = props.unwrap();
        let id = identity::device_id(&props, &serial).unwrap().to_string();
        assert!(id.starts_with("emulator:"), "{id}");
        let dir = tempfile::tempdir().unwrap();
        let cfg = config(dir.path(), Adb::new(proxy(real_adb(), &serial).await), id.clone());
        let socket = cfg.socket.clone();
        let daemon = tokio::spawn(ictl_android_daemon::run(cfg));
        Self { _dir: dir, socket, real, serial, id, daemon }
    }

    async fn stop(self) {
        self.daemon.abort();
        let _ = self.daemon.await;
    }

    /// `cmd` in the emulator's shell, through the real adb server
    async fn shell(&self, cmd: &str) -> String {
        let out = self.real.shell(&self.serial, cmd, Duration::from_secs(15)).await.unwrap();
        out.text()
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

/// The agent ready within `max`, or the test fails with what the daemon says
async fn wait_ready(socket: &Path, max: Duration) -> Duration {
    match until(socket, true, max).await {
        Some(took) => took,
        None => {
            let (r, _) = ask(socket, &Request::Status).await;
            panic!("the agent wasn't ready within {max:?}: {}", first_lines(&r, 3))
        }
    }
}

async fn force_stop(adb: &Adb, serial: &str, package: &str) {
    let out = adb.shell(serial, &format!("am force-stop {package}"), Duration::from_secs(15)).await.unwrap();
    assert_eq!(out.code, 0, "am force-stop {package}");
}

// ------------------------------------------------------------------ requests and what they answer

/// `req` answered in English, and how long that took
async fn ask(socket: &Path, req: &Request) -> (Response, Duration) {
    let t0 = Instant::now();
    let call = ictl_protocol::call(socket, req, Some(Duration::from_secs(120)));
    let r = ictl_l10n::scope(ictl_l10n::Lang::En, call).await.unwrap_or_else(|e| panic!("{req:?}: {e}"));
    (r, t0.elapsed())
}

/// The text of an answer that isn't an error
fn text_of(r: &Response) -> &str {
    match r {
        Response::Text { text, .. } => text,
        Response::Image { caption, .. } => caption,
        Response::Error { message, failure, .. } => panic!("an error: {message} ({failure:?})"),
    }
}

/// `req`, answered with a text that starts with `prefix` (the iOS words the earlier tasks locked); printed with its
/// time. The answer
async fn expect(socket: &Path, step: &str, req: Request, prefix: &str) -> Response {
    let (r, took) = ask(socket, &req).await;
    eprintln!("[{step}] {:.2} s: {}", took.as_secs_f64(), first_lines(&r, 4));
    let text = text_of(&r);
    assert!(text.starts_with(prefix), "[{step}] {req:?}: expected “{prefix}…”, got “{text}”");
    r
}

/// The first `n` lines of an answer, for the log
fn first_lines(r: &Response, n: usize) -> String {
    let text = match r {
        Response::Text { text, .. } => text.clone(),
        Response::Image { caption, .. } => format!("<image> {caption}"),
        Response::Error { message, failure, .. } => format!("<error {failure:?}> {message}"),
    };
    let mut lines: Vec<&str> = text.lines().take(n).collect();
    if text.lines().count() > n {
        lines.push("…");
    }
    lines.join(" | ")
}

fn elements_of(r: &Response) -> Vec<ElementData> {
    match r {
        Response::Text { data: Some(Data::Elements { elements, .. }), .. } => elements.clone(),
        other => panic!("no elements: {other:?}"),
    }
}

fn list(limit: usize) -> Request {
    Request::ListElements { filter: String::new(), limit, max_age_ms: 0, keep_locked: false }
}

/// The screen in points (`Request::Status`)
async fn screen(socket: &Path) -> (f64, f64) {
    match ask(socket, &Request::Status).await.0 {
        Response::Text { data: Some(Data::Status(s)), .. } => (s.width.unwrap(), s.height.unwrap()),
        other => panic!("no status: {other:?}"),
    }
}

/// Settings' search bar, by its words in English or Spanish
fn search_bar(elements: &[ElementData]) -> String {
    let found = elements.iter().find(|e| {
        let l = e.label.to_lowercase();
        l.contains("search") || l.contains("buscar")
    });
    found.unwrap_or_else(|| panic!("no search bar among {elements:?}")).label.clone()
}

/// The middle of an element
fn middle(e: &ElementData) -> (f64, f64) {
    (e.x + e.width / 2.0, e.y + e.height / 2.0)
}

/// Settings ended, with its search (another package, in Settings' task)
async fn stop_settings(adb: &Adb, serial: &str) {
    for package in ["com.android.settings", "com.google.android.settings.intelligence"] {
        force_stop(adb, serial, package).await;
    }
}

/// Settings opened afresh, at its first page, once it shows something
async fn fresh_settings(e: &OnEmulator) {
    launch_settings(e, "launch Settings").await;
}

/// Settings ended and launched again at `step`: the screen right after "Launched" ([`drawn`])
async fn launch_settings(e: &OnEmulator, step: &str) -> Response {
    stop_settings(&e.real, &e.serial).await;
    let req = Request::LaunchApp { app: "com.android.settings".into() };
    let t0 = Instant::now();
    expect(&e.socket, step, req, "Launched com.android.settings").await;
    drawn(&e.socket, t0.elapsed()).await
}

/// A launch that answered after this took about the 8 s it may wait for the app to draw (`LAUNCH_WAIT`): the host is
/// slow, and the app may still be drawing
const SLOW_LAUNCH: Duration = Duration::from_millis(7500);

/// The screen right after a launch answered "Launched" in `launch_took`. The launch waits for the app to draw
/// something, so the first read shows elements; one more read is allowed. Only after a launch that took about its
/// 8 s ([`SLOW_LAUNCH`]: a loaded host; `am start -W` said 8.4 s for Settings once) is the screen read every 500 ms
/// for up to 20 s
async fn drawn(socket: &Path, launch_took: Duration) -> Response {
    let slow = launch_took >= SLOW_LAUNCH;
    let t0 = Instant::now();
    let mut reads = 0;
    loop {
        let (r, _) = ask(socket, &list(200)).await;
        reads += 1;
        if !elements_of(&r).is_empty() {
            if reads > 1 {
                let after = t0.elapsed().as_secs_f64();
                eprintln!("[drawn] read {reads}, {after:.2} s after the launch's answer (launch {launch_took:.2?})");
            }
            return r;
        }
        assert!(
            slow || reads < 2,
            "nothing on screen {reads} reads after “Launched” (answered in {launch_took:.2?}): the launch didn't wait \
             for the app to draw"
        );
        assert!(
            t0.elapsed() < Duration::from_secs(20),
            "nothing on screen 20 s after a slow launch ({launch_took:.2?})"
        );
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

/// Rows of Settings' first page, in English or Spanish (lower case)
const SETTINGS_ROWS: [&str; 12] = [
    "network & internet",
    "connected devices",
    "apps",
    "battery",
    "display",
    "sound",
    "redes e internet",
    "dispositivos conectados",
    "aplicaciones",
    "batería",
    "pantalla",
    "sonido",
];

/// Times `n` reads of the whole screen
async fn time_lists(socket: &Path, n: usize) -> Vec<Duration> {
    let mut times = Vec::new();
    for _ in 0..n {
        let (r, took) = ask(socket, &list(200)).await;
        text_of(&r);
        times.push(took);
    }
    times
}

/// What `then=elements` does after an action (`ictl-mcp`'s `server.rs`): the screen settled, then read
async fn then_elements(socket: &Path) -> Response {
    let (r, _) = ask(socket, &Request::Settle { max_ms: 1500 }).await;
    text_of(&r);
    let read = Request::ListElements { filter: String::new(), limit: 80, max_age_ms: 1500, keep_locked: false };
    let (r, _) = ask(socket, &read).await;
    text_of(&r);
    r
}

fn secs(times: &[Duration]) -> String {
    times.iter().map(|t| format!("{:.2}", t.as_secs_f64())).collect::<Vec<_>>().join(", ")
}

// ------------------------------------------------------------------ the tests

/// The daemon pinned to the emulator gets its agent ready within 60 s; stopped, the agent is started again and ready
/// within 60 s
#[tokio::test]
#[ignore = "needs an emulator: see the module docs"]
async fn daemon_gets_ready_on_emulator() {
    let _one = EMULATOR.lock().await;
    let e = OnEmulator::start().await;

    let first = until(&e.socket, true, Duration::from_secs(60)).await;
    eprintln!("ready after {first:?}");
    assert!(first.is_some(), "the agent wasn't ready within 60 s");

    force_stop(&e.real, &e.serial, SERVER_PACKAGE).await;
    let stopped = Instant::now();
    let down = until(&e.socket, false, Duration::from_secs(60)).await;
    let again = until(&e.socket, true, Duration::from_secs(60)).await;
    eprintln!("seen not ready after {down:?}, ready again {:?} after the stop", stopped.elapsed());
    assert!(down.is_some(), "the stop was never seen");
    assert!(again.is_some() && stopped.elapsed() <= Duration::from_secs(60), "not ready again within 60 s");
    // the agent the daemon started stays running, as a daemon that stops leaves it
    e.stop().await;
}

/// Every tool on the emulator, through the control socket, in the order of the plan's task D12; install and uninstall
/// last (uninstalling the agent's test APK stops the agent: reinstalled at once, it is ready again within 90 s). Prints
/// each answer and its time, and the times of a read and of a tap with `then=elements`
#[tokio::test]
#[ignore = "needs an emulator: see the module docs"]
async fn eighteen_tools_on_emulator() {
    let _one = EMULATOR.lock().await;
    let e = OnEmulator::start().await;
    let s = e.socket.clone();
    let s = s.as_path();
    eprintln!("ready after {:?}", wait_ready(s, Duration::from_secs(90)).await);

    // 1-3: looks that don't need an app
    let r = expect(s, "1 status", Request::Status, "Daemon: Ready\nAgent ready: True\nLocked: unlocked").await;
    assert!(text_of(&r).contains("Platform: Android "), "{r:?}");
    let r = expect(s, "2 list_devices", Request::ListDevices { links: true }, "1 connected, IPHONE_UDID pins").await;
    match &r {
        Response::Text { data: Some(Data::Devices { devices }), .. } => {
            assert_eq!(devices.len(), 1, "{devices:?}");
            assert_eq!(devices[0].udid, e.id);
        }
        other => panic!("no devices: {other:?}"),
    }
    let (r, took) = ask(s, &Request::Screenshot { region: None, max_age_ms: 0 }).await;
    eprintln!("[3 screenshot] {:.2} s: {}", took.as_secs_f64(), first_lines(&r, 2));
    assert!(matches!(&r, Response::Image { jpeg_base64, .. } if !jpeg_base64.is_empty()), "{r:?}");

    // 4-5: Settings, and what it shows
    let r = launch_settings(&e, "4 launch_app").await;
    eprintln!("[5 list_elements] {}", first_lines(&r, 4));
    let elements = elements_of(&r);
    let own = elements.iter().any(|el| {
        let l = el.label.to_lowercase();
        SETTINGS_ROWS.iter().any(|row| l.contains(row))
    });
    let labels: Vec<&String> = elements.iter().map(|el| &el.label).collect();
    assert!(own, "Settings' own rows aren't on screen right after “Launched”: {labels:?}");
    let reads = time_lists(s, 5).await;
    eprintln!("TIMING list_elements (5 reads): {} s", secs(&reads));

    // 6-9: the search field, typed into, replaced, waited for
    let bar = search_bar(&elements);
    let tap =
        Request::TapElement { text: bar.clone(), index: 0, max_age_ms: 0, scroll: None, selector: Default::default() };
    expect(s, "6 tap_element", tap, "Tapped").await;
    // the search page opens with its field focused and the keyboard coming up: what `then=elements` waits for
    then_elements(s).await;
    let typed = Request::TypeText { text: "wifi".into(), submit: false };
    let r = expect(s, "7 type_text", typed, "Typed 4 characters").await;
    assert!(
        matches!(&r, Response::Text { outcome: Some(o), .. } if o.field_verified == Some(true)),
        "not read back: {r:?}"
    );
    let replace = Request::ReplaceText { text: "bluetooth".into(), submit: false };
    let r = expect(s, "8 replace_text", replace, "Replaced the field with 9 characters").await;
    assert!(
        matches!(&r, Response::Text { outcome: Some(o), .. } if o.field_verified == Some(true)),
        "not read back: {r:?}"
    );
    let wait = Request::WaitFor { text: "bluetooth".into(), timeout_ms: 5000, selector: Default::default() };
    expect(s, "9 wait_for", wait, "Appeared: ").await;

    // 10-14: back to Settings' first page; a swipe, a scan, a long press, a tap
    for n in 1..=2 {
        let back = Request::PressButton { button: "back".into() };
        expect(s, &format!("10 press_button back #{n}"), back, "Pressed back").await;
    }
    let (w, h) = screen(s).await;
    let swipe = Request::Swipe { from: (w / 2.0, h * 0.7), to: (w / 2.0, h * 0.4), seconds: 0.3, hold: 0.0 };
    expect(s, "11 swipe", swipe, "Swiped (").await;
    let scan =
        ScrollCollect { down: true, max_scrolls: 3, filter: String::new(), until: String::new(), limit: 60, x: None };
    let r = expect(s, "12 scroll_collect", Request::ScrollCollect(scan), "Scrolled ").await;
    assert!(matches!(&r, Response::Text { data: Some(Data::ScrollCollection { .. }), .. }), "{r:?}");
    // a row's label, pressed long: Settings' rows have no menu of their own
    let rows = elements_of(&ask(s, &list(200)).await.0);
    let row = rows.iter().rfind(|e| e.y > h * 0.25 && e.y + e.height < h * 0.85).cloned();
    let at = row.as_ref().map(middle).unwrap_or((w / 2.0, h / 2.0));
    let press = Request::LongPress { x: at.0, y: at.1, seconds: 1.0 };
    expect(s, "13 long_press", press, "Long-pressed (").await;
    // a tap on that row opens its page: what the tap and `then=elements` take
    let t0 = Instant::now();
    expect(s, "14 tap", Request::Tap { x: at.0, y: at.1, count: 1 }, "Tapped (").await;
    let tap_alone = t0.elapsed();
    let after = then_elements(s).await;
    let tap_then = t0.elapsed();
    eprintln!(
        "TIMING tap {:.2} s, tap + then=elements {:.2} s ({} elements after)",
        tap_alone.as_secs_f64(),
        tap_then.as_secs_f64(),
        elements_of(&after).len()
    );

    // 15-18: home, the apps, a link, the app it opened ended
    expect(s, "15 press_button home", Request::PressButton { button: "home".into() }, "Pressed home").await;
    let r = expect(s, "16 list_apps", Request::ListApps { include_system: false }, "").await;
    assert!(matches!(&r, Response::Text { data: Some(Data::Apps { apps }), .. } if !apps.is_empty()), "{r:?}");
    let r =
        expect(s, "17 open_url", Request::OpenUrl { url: "https://example.com".into() }, "Opened https://example.com")
            .await;
    let browser = text_of(&r)
        .split_once("(foreground ")
        .and_then(|(_, rest)| rest.split(')').next())
        .unwrap_or("com.android.chrome")
        .to_owned();
    let end = Request::TerminateApp { app: browser.clone() };
    expect(s, "18 terminate_app", end, &format!("Terminated {browser}")).await;

    // 19-22: the developer tools, the alert check, the selection
    let logs =
        Request::AppLogs { process: String::new(), grep: String::new(), since_secs: 60, limit: 20, errors_only: false };
    expect(s, "19 app_logs", logs, "In the last 60 s, ").await;
    let r =
        expect(s, "20 crash_reports", Request::CrashReports { filter: String::new(), name: String::new() }, "").await;
    let crashes = text_of(&r);
    assert!(crashes.starts_with("No crash reports") || crashes.starts_with("Crash reports (newest first"), "{crashes}");
    expect(s, "home", Request::PressButton { button: "home".into() }, "Pressed home").await;
    let r = expect(s, "21 alert_check", Request::AlertCheck, "").await;
    assert!(
        matches!(&r, Response::Text { data: Some(Data::Alert { text: None }), .. }),
        "an alert on the home screen: {r:?}"
    );
    // pinned (rule P7): automatic selection is refused, the device itself is selected again
    let auto = Request::SelectDevice { device: "auto".into(), source: Some("test".into()) };
    let (r, _) = ask(s, &auto).await;
    eprintln!("[22 select_device auto] {}", first_lines(&r, 2));
    match &r {
        Response::Error { message, .. } => {
            assert!(message.starts_with(&format!("IPHONE_UDID pins {}; to go back to automatic", e.id)), "{message}")
        }
        other => panic!("automatic selection while pinned: {other:?}"),
    }
    let again = Request::SelectDevice { device: e.id.clone(), source: Some("test".into()) };
    expect(s, "22 select_device", again, "Already controlling ").await;

    // last: the agent's test APK uninstalled, installed again at once; the agent ready again within 90 s
    let gone = Request::UninstallApp { app: TEST_PACKAGE.into() };
    expect(s, "23 uninstall_app", gone, &format!("Uninstalled {TEST_PACKAGE}")).await;
    let apk = var("ICTL_U2_TEST_APK");
    let back = Request::InstallApp { path: apk.clone() };
    let reinstalled = Instant::now();
    expect(s, "24 install_app", back, &format!("Installed {apk}")).await;
    // Status may still say ready before the supervision sees the agent gone: a read of the screen is the proof
    let read_again = loop {
        let (r, _) = ask(s, &list(20)).await;
        if matches!(r, Response::Text { .. }) {
            break reinstalled.elapsed();
        }
        eprintln!("[after the install] {}", first_lines(&r, 1));
        assert!(reinstalled.elapsed() < Duration::from_secs(90), "no read of the screen within 90 s of the install");
        tokio::time::sleep(Duration::from_secs(1)).await;
    };
    wait_ready(s, Duration::from_secs(90)).await;
    eprintln!("screen read again {read_again:?}, ready {:?} after the install", reinstalled.elapsed());
    expect(s, "status", Request::Status, "Daemon: Ready\nAgent ready: True").await;
    e.stop().await;
}

/// What earlier tasks left to check on a device (the ledger's "Carry to D12"): the lock and the unlock that follows it,
/// a held swipe and a tap sequence, typing Unicode and a newline, and the time of a tap by name with `then=elements`.
/// Prints what it sees; asserts only what the daemon promises
#[tokio::test]
#[ignore = "needs an emulator: see the module docs"]
async fn carries_on_emulator() {
    let _one = EMULATOR.lock().await;
    let e = OnEmulator::start().await;
    let s = e.socket.clone();
    let s = s.as_path();
    wait_ready(s, Duration::from_secs(90)).await;
    let (w, h) = screen(s).await;

    // the lock: pressed on a lit screen, then on a dark one; a look afterwards unlocks first. Only on an emulator
    // said to have no screen lock: one with a PIN would stay locked until someone types it
    if std::env::var("ICTL_TEST_LOCK").is_ok_and(|v| v == "1") {
        expect(s, "home", Request::PressButton { button: "home".into() }, "Pressed home").await;
        let lock = Request::PressButton { button: "lock".into() };
        let (r, took) = ask(s, &lock).await;
        eprintln!("CARRY lock (lit screen) {:.2} s: {}", took.as_secs_f64(), first_lines(&r, 3));
        eprintln!("CARRY power after lock: {}", wakefulness(&e).await);
        let (r2, took2) = ask(s, &lock).await;
        eprintln!("CARRY lock (dark screen) {:.2} s: {}", took2.as_secs_f64(), first_lines(&r2, 3));
        let (st, _) = ask(s, &Request::Status).await;
        eprintln!("CARRY status while locked: {}", first_lines(&st, 3));
        let (r3, took3) = ask(s, &list(50)).await;
        eprintln!("CARRY list after lock {:.2} s: {}", took3.as_secs_f64(), first_lines(&r3, 2));
        eprintln!("CARRY power after the look: {}", wakefulness(&e).await);
        assert_eq!(text_of(&r), "Locked", "{r:?}");
        assert!(text_of(&r3).contains("the phone was locked and was unlocked first"), "{r3:?}");
    } else {
        eprintln!("CARRY lock: not checked (set ICTL_TEST_LOCK=1 on an emulator without a screen lock)");
    }

    // the alert check on an ordinary screen
    let (r, _) = ask(s, &Request::AlertCheck).await;
    eprintln!("CARRY alert_check on the home screen: {r:?}");

    // typing: Unicode through setText, read back; a newline
    fresh_settings(&e).await;
    let bar = search_bar(&elements_of(&ask(s, &list(200)).await.0));
    let tap = Request::TapElement { text: bar, index: 0, max_age_ms: 0, scroll: None, selector: Default::default() };
    let t0 = Instant::now();
    let (r, _) = ask(s, &tap).await;
    text_of(&r);
    then_elements(s).await;
    eprintln!("TIMING tap_element + then=elements {:.2} s", t0.elapsed().as_secs_f64());
    let (r, _) = ask(s, &Request::TypeText { text: "café ✓".into(), submit: false }).await;
    eprintln!("CARRY type “café ✓”: {} / {r:?}", first_lines(&r, 2));
    let (r, _) = ask(s, &Request::ReplaceText { text: "a\nb".into(), submit: false }).await;
    eprintln!("CARRY replace “a\\nb”: {} / {r:?}", first_lines(&r, 3));
    let (r, _) = ask(s, &Request::TypeText { text: "c\nd".into(), submit: false }).await;
    eprintln!("CARRY type “c\\nd”: {} / {r:?}", first_lines(&r, 3));
    let field = elements_of(&ask(s, &list(10)).await.0);
    eprintln!("CARRY the screen after: {:?}", field.iter().take(6).map(|e| &e.label).collect::<Vec<_>>());

    // a tap sequence on Clock's timer keypad
    expect(s, "home", Request::PressButton { button: "home".into() }, "Pressed home").await;
    tap_sequence_on_timer(&e, s).await;

    // timings on Settings' first page
    fresh_settings(&e).await;
    let reads = time_lists(s, 5).await;
    eprintln!("TIMING list_elements (5 reads): {} s", secs(&reads));
    // last: a held swipe, an icon of the home screen dragged to an empty place and back (the launcher saves its
    // layout after a drag, which on a small emulator slows what comes next for a while)
    held_swipe_on_home(s, w, h).await;
    e.stop().await;
}

/// `mWakefulness` as `dumpsys power` says it
async fn wakefulness(e: &OnEmulator) -> String {
    let dump = e.shell("dumpsys power").await;
    let line = dump.lines().map(str::trim).find(|l| l.starts_with("mWakefulness="));
    line.unwrap_or("mWakefulness=?").to_owned()
}

/// An icon of the home screen held 1 s, dragged up to a place where nothing is, and back: the hold is what lets the
/// launcher pick it up (a plain swipe would scroll or open the app drawer)
async fn held_swipe_on_home(s: &Path, w: f64, h: f64) {
    expect(s, "home", Request::PressButton { button: "home".into() }, "Pressed home").await;
    let before = elements_of(&ask(s, &list(200)).await.0);
    eprintln!("CARRY home screen: {:?}", before.iter().map(|e| (&e.label, middle(e))).collect::<Vec<_>>());
    // an icon of the workspace above the dock: small, in the lower half
    let icon = before
        .iter()
        .filter(|e| e.width < w / 3.0 && e.height < h / 6.0 && e.y > h * 0.5 && e.y + e.height < h * 0.85)
        .filter(|e| !e.label.is_empty())
        .min_by(|a, b| a.y.total_cmp(&b.y))
        .cloned();
    let Some(icon) = icon else {
        eprintln!("CARRY held swipe: no icon on the workspace, not checked");
        return;
    };
    let from = middle(&icon);
    let to = (from.0, h * 0.4);
    // what is there, but the page itself (a container as big as the screen)
    let small = |e: &&ElementData| e.width < w * 0.9 || e.height < h * 0.5;
    let taken = before
        .iter()
        .filter(small)
        .any(|e| e.x <= to.0 && to.0 <= e.x + e.width && e.y <= to.1 && to.1 <= e.y + e.height);
    if taken {
        let what: Vec<&String> = before
            .iter()
            .filter(small)
            .filter(|e| e.x <= to.0 && to.0 <= e.x + e.width && e.y <= to.1 && to.1 <= e.y + e.height)
            .map(|e| &e.label)
            .collect();
        eprintln!("CARRY held swipe: {what:?} at {to:?}, not checked");
        return;
    }
    let drag = Request::Swipe { from, to, seconds: 0.8, hold: 1.0 };
    let (r, _) = ask(s, &drag).await;
    eprintln!("CARRY held swipe {from:?} -> {to:?}: {}", first_lines(&r, 2));
    // the launcher animates the drop: the screen settled, as `then=elements` waits for it, read again till it shows
    let mut moved = None;
    for _ in 0..3 {
        let after = elements_of(&then_elements(s).await);
        moved = after.iter().find(|e| e.label == icon.label).map(middle);
        if moved.is_some() {
            break;
        }
    }
    eprintln!("CARRY held swipe: “{}” was at {from:?}, now at {moved:?}", icon.label);
    let Some(now) = moved else {
        panic!(
            "“{}” isn't on the home screen after the held swipe from {from:?} to {to:?}: the home layout may have \
             changed; look at the emulator and put the icon back by hand",
            icon.label
        );
    };
    if (now.1 - from.1).abs() > 20.0 {
        let back = Request::Swipe { from: now, to: from, seconds: 0.8, hold: 1.0 };
        let (r, _) = ask(s, &back).await;
        let last = elements_of(&then_elements(s).await);
        let at = last.iter().find(|e| e.label == icon.label).map(middle);
        eprintln!("CARRY held swipe back: {} — “{}” now at {at:?}", first_lines(&r, 1), icon.label);
    }
}

/// Clock's timer keypad: three digits tapped in one gesture (one finger, lifted between the points) set the timer
/// to them. The timer isn't started, and Clock is ended afterwards
async fn tap_sequence_on_timer(e: &OnEmulator, s: &Path) {
    force_stop(&e.real, &e.serial, "com.google.android.deskclock").await;
    let launch = Request::LaunchApp { app: "com.google.android.deskclock".into() };
    let (r, _) = ask(s, &launch).await;
    eprintln!("CARRY launch Clock: {}", first_lines(&r, 3));
    // nothing is tapped unless Clock is the app in front
    let in_front = in_front(e, "com.google.android.deskclock", Duration::from_secs(15)).await;
    assert!(in_front, "Clock isn't in front 15 s after its launch: nothing tapped");
    let (r, _) = ask(s, &Request::AlertCheck).await;
    eprintln!("CARRY alert_check in Clock: {r:?}");
    let tabs = elements_of(&ask(s, &list(200)).await.0);
    let timer = tabs.iter().find(|e| {
        let l = e.label.to_lowercase();
        ["timer", "timers", "temporizador", "temporizadores"].contains(&l.as_str())
    });
    let Some(timer) = timer.cloned() else {
        eprintln!("CARRY tap sequence: no Timer tab among {:?}", tabs.iter().map(|e| &e.label).collect::<Vec<_>>());
        return;
    };
    let at = middle(&timer);
    ask(s, &Request::Tap { x: at.0, y: at.1, count: 1 }).await;
    let keys = elements_of(&then_elements(s).await);
    let key = |d: &str| keys.iter().find(|e| e.label == d).map(middle);
    let (Some(one), Some(two), Some(three)) = (key("1"), key("2"), key("3")) else {
        eprintln!("CARRY tap sequence: no keypad among {:?}", keys.iter().map(|e| &e.label).collect::<Vec<_>>());
        return;
    };
    let seq = Request::TapSequence { points: vec![one, two, three] };
    let (r, _) = ask(s, &seq).await;
    eprintln!("CARRY tap_sequence 1,2,3: {}", first_lines(&r, 2));
    let after = elements_of(&then_elements(s).await);
    let shown: Vec<&String> =
        after.iter().map(|e| &e.label).filter(|l| l.chars().any(|c| c.is_ascii_digit())).collect();
    eprintln!("CARRY the timer shows: {shown:?}");
    force_stop(&e.real, &e.serial, "com.google.android.deskclock").await;
}

/// `package` is the activity in front (`topResumedActivity`) within `max`, looked at every 500 ms
async fn in_front(e: &OnEmulator, package: &str, max: Duration) -> bool {
    let t0 = Instant::now();
    loop {
        let dump = e.shell("dumpsys activity activities").await;
        let top = dump.lines().map(str::trim).find(|l| l.starts_with("topResumedActivity="));
        if top.is_some_and(|l| l.contains(&format!(" {package}/"))) {
            return true;
        }
        if t0.elapsed() >= max {
            eprintln!("[in front] {}", top.unwrap_or("topResumedActivity=?"));
            return false;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

// ------------------------------------------------------------------ the MCP server, on the daemon

/// The `iphone-control` binary: `ICTL_TEST_CLI_BIN`, else the workspace's debug build
fn cli_bin() -> PathBuf {
    if let Ok(p) = std::env::var("ICTL_TEST_CLI_BIN") {
        return PathBuf::from(p);
    }
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/debug/iphone-control");
    assert!(p.exists(), "{} is missing: cargo build -p iphone-control, or set ICTL_TEST_CLI_BIN", p.display());
    p
}

/// An MCP server over stdio (`iphone-control --socket <socket> mcp --local`), talked to as a client does
struct Mcp {
    child: tokio::process::Child,
    stdin: tokio::process::ChildStdin,
    lines: tokio::io::Lines<BufReader<tokio::process::ChildStdout>>,
    next: u64,
}

impl Mcp {
    async fn start(socket: &Path, data: &Path) -> Self {
        let mut child = tokio::process::Command::new(cli_bin())
            .arg("--socket")
            .arg(socket)
            .arg("--data-dir")
            .arg(data)
            .args(["mcp", "--local"])
            .env("IPHONE_CONTROL_LANG", "en")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        let lines = BufReader::new(child.stdout.take().unwrap()).lines();
        Self { child, stdin, lines, next: 1 }
    }

    async fn send(&mut self, msg: Value) {
        self.stdin.write_all(format!("{msg}\n").as_bytes()).await.unwrap();
        self.stdin.flush().await.unwrap();
    }

    /// A request, and its result (notifications the server sends meanwhile are skipped)
    async fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next;
        self.next += 1;
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})).await;
        loop {
            let line = tokio::time::timeout(Duration::from_secs(120), self.lines.next_line()).await;
            let line = line.expect("no answer within 120 s").unwrap().expect("the MCP server ended");
            let msg: Value = serde_json::from_str(&line).unwrap_or_else(|e| panic!("{e}: {line}"));
            if msg["id"] == json!(id) {
                assert!(msg.get("error").is_none(), "{method}: {msg}");
                return msg["result"].clone();
            }
        }
    }

    async fn call(&mut self, tool: &str, args: Value) -> (bool, String) {
        let r = self.request("tools/call", json!({"name": tool, "arguments": args})).await;
        let text = r["content"]
            .as_array()
            .map(|c| c.iter().filter_map(|p| p["text"].as_str()).collect::<Vec<_>>().join("\n"))
            .unwrap_or_default();
        (r["isError"] == json!(true), text)
    }

    async fn stop(mut self) {
        drop(self.stdin);
        let _ = tokio::time::timeout(Duration::from_secs(5), self.child.wait()).await;
        let _ = self.child.kill().await;
    }
}

/// The MCP server (`iphone-control … mcp --local`, a separate process) on the daemon's socket: `iphone_list_elements`
/// shows Settings as the daemon's own `ListElements` does, and `iphone_tap_element` taps its search bar as
/// `TapElement` does
#[tokio::test]
#[ignore = "needs an emulator and the iphone-control binary: see the module docs"]
async fn mcp_on_emulator() {
    let _one = EMULATOR.lock().await;
    let e = OnEmulator::start().await;
    let s = e.socket.clone();
    let s = s.as_path();
    wait_ready(s, Duration::from_secs(90)).await;
    fresh_settings(&e).await;
    let direct = elements_of(&ask(s, &list(200)).await.0);
    let bar = search_bar(&direct);

    let data = e._dir.path().join("mcp-data");
    let mut mcp = Mcp::start(s, &data).await;
    let init = json!({
        "protocolVersion": "2025-06-18",
        "capabilities": {},
        "clientInfo": {"name": "emulator-test", "version": "0"}
    });
    let r = mcp.request("initialize", init).await;
    eprintln!("[mcp initialize] server {}", r["serverInfo"]);
    mcp.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"})).await;

    let t0 = Instant::now();
    let (err, text) = mcp.call("iphone_list_elements", json!({})).await;
    eprintln!("[mcp iphone_list_elements] {:.2} s, error {err}:\n{text}", t0.elapsed().as_secs_f64());
    assert!(!err, "{text}");
    for label in direct.iter().map(|e| e.label.as_str()).filter(|l| !l.is_empty()).take(5) {
        assert!(text.contains(label), "“{label}” read directly, not through MCP:\n{text}");
    }

    let t0 = Instant::now();
    let (err, text) = mcp.call("iphone_tap_element", json!({"text": bar})).await;
    eprintln!("[mcp iphone_tap_element] {:.2} s, error {err}:\n{text}", t0.elapsed().as_secs_f64());
    assert!(!err, "{text}");
    assert!(text.starts_with("Tapped"), "{text}");
    mcp.stop().await;

    expect(s, "home", Request::PressButton { button: "home".into() }, "Pressed home").await;
    e.stop().await;
}
