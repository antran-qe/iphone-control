//! The logs and the crash reports through the request pipeline: read with adb on the device controlled (the daemon's
//! [`FakeRemote`](crate::tools::apps::FakeRemote) here), the agent not needed

use ictl_android::fake::stdout;
use ictl_android::ops::ShellOutput;
use ictl_protocol::{DeviceState, Request};

use crate::core::CallCtx;
use crate::dispatch::tests::{PREFLIGHT, Rig, error, rig_with, text};
use crate::tools::logs::{MAX_REPORT_CHARS, logcat_since};

const DATE: &str = "date '+%Y-%m-%d %H:%M:%S'";
const CRASH: &str = "logcat -b crash -d -v threadtime";
/// The crash buffer of an emulator, written by hand in `logcat -b crash -d -v threadtime`'s format: two Java crashes
/// and a native one, placeholder packages
const CRASH_BUFFER: &str = include_str!("../../../tests/fixtures/crash-buffer.txt");

/// A daemon controlling the emulator, its agent still starting: logs need adb alone
async fn rig() -> Rig {
    rig_with(None, DeviceState::WdaStarting { last_error: None }).await
}

/// What the daemon's remote prints for commands starting with `prefix`
fn prints(r: &Rig, prefix: &str, out: ShellOutput) {
    r.d.fake_remote.outputs.lock().unwrap().push((prefix.into(), out));
}

/// What the daemon ran through adb
fn ran(r: &Rig) -> Vec<String> {
    r.d.fake_remote.ops.lock().unwrap().clone()
}

fn logs(process: &str, grep: &str, since_secs: u64, limit: usize, errors_only: bool) -> Request {
    Request::AppLogs { process: process.into(), grep: grep.into(), since_secs, limit, errors_only }
}

fn crashes(filter: &str, name: &str) -> Request {
    Request::CrashReports { filter: filter.into(), name: name.into() }
}

const LINES: &str = "--------- beginning of main\n\
    12-21 09:59:31.101  4321  4321 I ActivityManager: Start proc 4321:com.example.app\n\
    12-21 09:59:40.202  4321  4330 D OkHttp: --> GET https://x.test/feed\n\
    12-21 09:59:41.303  4321  4330 W OkHttp: slow response: 2100 ms\n\
    12-21 09:59:42.404  4321  4321 E ExampleApp: Request failed: TIMEOUT\n\
    12-21 09:59:43.505   812   812 F libc: Fatal signal 6 (SIGABRT)\n\
    12-21 09:59:44.606   900   950 V Example.Sync: tick\n";

/// The device's own clock less `since`, in logcat's `-T` format; the last `limit` lines of what it printed
#[tokio::test]
async fn logcat_since_and_limit() {
    let r = rig().await;
    prints(&r, "date", stdout("2026-12-21 10:00:30\n"));
    prints(&r, "logcat -d", stdout(LINES));
    assert_eq!(
        text(r.call(logs("", "", 60, 2, false), CallCtx::default()).await),
        "In the last 60 s, 2 lines match:\n\
         12-21 09:59:43.505   812   812 F libc: Fatal signal 6 (SIGABRT)\n\
         12-21 09:59:44.606   900   950 V Example.Sync: tick"
    );
    assert_eq!(
        ran(&r),
        [format!("shell({DATE})"), "shell(logcat -d -v threadtime -T '12-21 09:59:30.000')".into()],
        "nothing of the request but the time it formats reaches the shell"
    );
    // across midnight and the year
    assert_eq!(logcat_since("2027-01-01 00:10:00\n", 3600).as_deref(), Some("12-31 23:10:00.000"));
    assert_eq!(logcat_since("2028-03-01 00:00:05", 10).as_deref(), Some("02-29 23:59:55.000"));
    assert_eq!(logcat_since("not a date", 10), None);
}

#[tokio::test]
async fn errors_only_keeps_e_and_f() {
    let r = rig().await;
    prints(&r, "date", stdout("2026-12-21 10:00:30\n"));
    prints(&r, "logcat -d", stdout(LINES));
    assert_eq!(
        text(r.call(logs("", "", 600, 100, true), CallCtx::default()).await),
        "In the last 600 s, 2 lines match:\n\
         12-21 09:59:42.404  4321  4321 E ExampleApp: Request failed: TIMEOUT\n\
         12-21 09:59:43.505   812   812 F libc: Fatal signal 6 (SIGABRT)"
    );
    // grep ignores case, and nothing matching says so
    assert_eq!(
        text(r.call(logs("", "timeout", 600, 100, false), CallCtx::default()).await),
        "In the last 600 s, 1 lines match:\n12-21 09:59:42.404  4321  4321 E ExampleApp: Request failed: TIMEOUT"
    );
    assert_eq!(
        text(r.call(logs("", "nowhere", 600, 100, false), CallCtx::default()).await),
        "In the last 600 s, 0 lines match: none."
    );
    assert!(ran(&r).iter().all(|op| !op.contains("timeout") && !op.contains("nowhere")), "grep is applied here");
}

/// A package that runs: its process's lines (`pidof`); one that doesn't, or a name that is no package: the lines
/// whose tag holds it
#[tokio::test]
async fn process_by_pid_else_by_tag() {
    let r = rig().await;
    prints(&r, "date", stdout("2026-12-21 10:00:30\n"));
    prints(&r, "pidof com.example.app", stdout("4321\n"));
    prints(&r, "pidof com.example.gone", ShellOutput { stdout: Vec::new(), stderr: Vec::new(), code: 1 });
    prints(&r, "logcat -d", stdout(LINES));
    let by_pid = text(r.call(logs("com.example.app", "", 600, 100, false), CallCtx::default()).await);
    assert_eq!(by_pid.lines().count(), 5, "{by_pid}");
    assert!(by_pid.lines().skip(1).all(|l| l.contains(" 4321 ")), "{by_pid}");
    let by_tag = text(r.call(logs("Example", "", 600, 100, false), CallCtx::default()).await);
    assert_eq!(
        by_tag,
        "In the last 600 s, 2 lines match:\n\
         12-21 09:59:42.404  4321  4321 E ExampleApp: Request failed: TIMEOUT\n\
         12-21 09:59:44.606   900   950 V Example.Sync: tick"
    );
    let not_running = text(r.call(logs("com.example.gone", "", 600, 100, false), CallCtx::default()).await);
    assert_eq!(not_running, "In the last 600 s, 0 lines match: none.");
    // what is no package id never reaches the shell
    let odd = text(r.call(logs("x;reboot", "", 600, 100, false), CallCtx::default()).await);
    assert_eq!(odd, "In the last 600 s, 0 lines match: none.");
    let pidof: Vec<String> = ran(&r).into_iter().filter(|op| op.contains("pidof")).collect();
    assert_eq!(pidof, ["shell(pidof com.example.app)", "shell(pidof Example)", "shell(pidof com.example.gone)"]);
}

#[tokio::test]
async fn the_limits_are_the_ios_daemons() {
    let r = rig().await;
    for req in [logs("", "", 3601, 10, false), logs("", "", 60, 0, false), logs("", "", 60, 1001, false)] {
        let (message, failure) = error(r.call(req, CallCtx::default()).await);
        assert_eq!(message, "since can be at most 3600 seconds, and limit must be between 1 and 1000");
        assert_eq!(failure, PREFLIGHT);
    }
    assert!(ran(&r).is_empty());
}

#[tokio::test]
async fn crash_split_and_named() {
    let r = rig().await;
    prints(&r, CRASH, stdout(CRASH_BUFFER));
    assert_eq!(
        text(r.call(crashes("", ""), CallCtx::default()).await),
        "Crash reports (newest first; pass one as name to read it):\n\
         12-21-102011.512-com.example.nativecrash\n\
         12-21-101745.120-com.example.worker\n\
         12-21-101502.345-com.example.crashy"
    );
    assert_eq!(
        text(r.call(crashes("CRASHY", ""), CallCtx::default()).await),
        "Crash reports (newest first; pass one as name to read it):\n12-21-101502.345-com.example.crashy"
    );
    assert_eq!(
        text(r.call(crashes("telegram", ""), CallCtx::default()).await),
        "No crash reports containing “telegram”"
    );
    // one report: its lines as logcat printed them, from its first line to the next report
    let java = text(r.call(crashes("", "12-21-101502.345-com.example.crashy"), CallCtx::default()).await);
    let want: Vec<&str> = CRASH_BUFFER.lines().skip(1).take(13).collect();
    assert_eq!(java, want.join("\n"));
    let native = text(r.call(crashes("", "12-21-102011.512-com.example.nativecrash"), CallCtx::default()).await);
    assert!(native.starts_with("12-21 10:20:11.512  5602  5602 F DEBUG   : *** *** ***"), "{native}");
    assert!(
        native.contains("Cause: null pointer dereference")
            && native.ends_with("(art_quick_invoke_stub+612) (BuildId: 89abcdef0123456789abcdef0123456789abcdef)")
    );
    let (message, _) = error(r.call(crashes("", "12-21-000000.000-com.example.none"), CallCtx::default()).await);
    assert_eq!(
        message,
        "No crash report is named “12-21-000000.000-com.example.none”; list them with iphone_crash_reports"
    );
    assert!(ran(&r).iter().all(|op| op == &format!("shell({CRASH})")), "{:?}", ran(&r));
}

#[tokio::test]
async fn no_crash_reports_is_said_so() {
    let r = rig().await;
    prints(&r, CRASH, stdout(""));
    assert_eq!(text(r.call(crashes("", ""), CallCtx::default()).await), "No crash reports");
}

/// A report longer than the iOS daemon's limit is cut there, saying so
#[tokio::test]
async fn a_long_report_is_cut() {
    let r = rig().await;
    let mut buffer = String::from("12-21 10:15:02.345  4321  4321 E AndroidRuntime: FATAL EXCEPTION: main\n");
    buffer += "12-21 10:15:02.345  4321  4321 E AndroidRuntime: Process: com.example.big, PID: 4321\n";
    for i in 0..1000 {
        buffer +=
            &format!("12-21 10:15:02.345  4321  4321 E AndroidRuntime: \tat com.example.big.Deep.f{i}(Deep.kt:1)\n");
    }
    let total = buffer.trim_end().chars().count();
    prints(&r, CRASH, stdout(&buffer));
    let report = text(r.call(crashes("", "12-21-101502.345-com.example.big"), CallCtx::default()).await);
    let tail = format!("\n… ({total} characters in total, only the first {MAX_REPORT_CHARS} returned)");
    assert!(report.ends_with(&tail), "{}", &report[report.len() - 200..]);
    assert_eq!(report.chars().count(), MAX_REPORT_CHARS + tail.chars().count());
}

#[tokio::test]
async fn crash_name_with_slash_refused() {
    let r = rig().await;
    for name in ["../x", "a/b", "x..y"] {
        let (message, _) = error(r.call(crashes("", name), CallCtx::default()).await);
        assert_eq!(message, "name must be a file name listed by iphone_crash_reports");
    }
    assert!(ran(&r).is_empty(), "nothing read");
}

/// Without a device controlled there is nothing to read
#[tokio::test]
async fn logs_without_a_device_are_refused() {
    let r = rig().await;
    r.d.inner.lock().await.current = None;
    let (message, failure) = error(r.call(logs("", "", 60, 10, false), CallCtx::default()).await);
    assert!(message.starts_with("No device is controlled ("), "{message}");
    assert_eq!(failure, PREFLIGHT);
    assert!(ran(&r).is_empty());
}
