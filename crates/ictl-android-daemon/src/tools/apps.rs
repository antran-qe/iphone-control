//! The apps: the packages installed, launching one, stopping one, opening a link, installing and uninstalling. The iOS
//! daemon's `tools/launch.rs` and `devtools.rs` (`install_app`, `uninstall_target_of`), their words; on Android
//! through the shell (`pm`, `cmd package`, `am`, spec 5.9). A package id goes into a shell line only once it is
//! one ([`is_package_id`]), anything else only quoted ([`quote`]).
//!
//! Install and uninstall take seconds to minutes and run without the device lock, which taps and reads wait for (the
//! iOS daemon's `Lane::Install` and `Lane::Apart`): through adb on the connection the agent is on ([`Remote`]).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ictl_android::adb::{Adb, AdbError, AdbTarget};
use ictl_android::ops::{AndroidOps, ShellOutput};
use ictl_behavior::notes::{TAP_ALERT, TAP_ALERT_EN, blocking};
use ictl_behavior::{Caches, Failure, Surface};
use ictl_protocol::{AppData, Data, Delivery, FailureStage};
use tokio::time::Instant;

use super::alert::SYSTEM;
use super::{device, profile};
use crate::apps::{
    Installed, LIST_PACKAGES, LIST_THIRD_PARTY, is_package_id, looks_like_package, parse_packages, resolve_app,
};
use crate::core::{Daemon, Inner, describe_state};
use crate::dev::Dev;
use crate::select::ApartWork;
use crate::supervise::Conn;
use crate::unlock::ensure_unlocked;

/// `pm`, `cmd package` and `am` answer at once; this only stops a frozen device from holding the lock
pub(crate) const PM_TIMEOUT: Duration = Duration::from_secs(10);
/// `pm uninstall` removes the app's files too
const UNINSTALL_TIMEOUT: Duration = Duration::from_secs(60);
/// What finds an app's activity for the home screen, before its package id
const RESOLVE_ACTIVITY: &str = "cmd package resolve-activity --brief -c android.intent.category.LAUNCHER";
/// What finds the app that opens a link ([`url_handler`]), before the link
const URL_HANDLER: &str = "cmd package resolve-activity --brief -a android.intent.action.VIEW -d";
/// How long a launched app or a link may take to come to the front (the iOS daemon's 8 s)
const LAUNCH_WAIT: Duration = Duration::from_secs(8);
/// Between two looks at the app in front while an app launches (the iOS daemon's `launch_app`)
const LAUNCH_POLL: Duration = Duration::from_millis(500);
/// Between two looks while a link opens (the iOS daemon's `open_url`)
const OPEN_POLL: Duration = Duration::from_millis(300);
/// A link the app in front opens itself counts as opened once this passed without another app coming (the iOS
/// daemon's `open_url`)
const SAME_APP_AFTER: Duration = Duration::from_secs(1);
/// How long an app in front may take to stop changing (the iOS daemon's `settle_launched`)
const SETTLE_LAUNCHED: Duration = Duration::from_secs(1);
/// Between two reads of the launched app's screen
const SETTLE_POLL: Duration = Duration::from_millis(100);
/// The least time from the launch to the answer: a tap during the opening animation is lost (the iOS daemon's
/// `LAUNCH_MIN`, regression case #13)
const LAUNCH_MIN: Duration = Duration::from_millis(800);
/// Between two looks for the maker's installer asking to confirm, while an install runs
const CONFIRM_POLL: Duration = Duration::from_secs(1);
/// The longest `terminate_app` waits, after `am force-stop`, for another window to have the focus
const TERMINATE_WAIT: Duration = Duration::from_secs(2);
/// Between two looks at the focus while `terminate_app` waits
const TERMINATE_POLL: Duration = Duration::from_millis(100);

/// The packages installed, sorted: the user's, or with `include_system` every one. Read once, then kept until an
/// install or an uninstall ([`Installed`])
pub(crate) async fn installed(g: &mut Inner, include_system: bool) -> Result<Vec<String>, Failure> {
    let kept = if include_system { &g.apps.all } else { &g.apps.user };
    if let Some(list) = kept {
        return Ok(list.clone());
    }
    let cmd = if include_system { LIST_PACKAGES } else { LIST_THIRD_PARTY };
    let list = package_list(cmd, &device(g)?.shell(cmd, PM_TIMEOUT).await?)?;
    let kept = if include_system { &mut g.apps.all } else { &mut g.apps.user };
    *kept = Some(list.clone());
    Ok(list)
}

/// The packages in what `cmd` ([`LIST_PACKAGES`], [`LIST_THIRD_PARTY`]) printed, sorted
fn package_list(cmd: &str, out: &ShellOutput) -> Result<Vec<String>, Failure> {
    if out.code != 0 {
        return Err(Failure::msg(ictl_l10n::trf!(
            "读不到已安装的 App：`{cmd}` 以 {} 退出",
            "Cannot read the installed apps: `{cmd}` exited with {}",
            out.code
        )));
    }
    let mut list = parse_packages(&out.text());
    list.sort();
    list.dedup();
    Ok(list)
}

/// The apps as `iphone_list_apps` gives them: Android has no cheap way to read an app's label over adb, so the
/// package id is the name too (plan decision 2). The iOS daemon's `"{name}\t{bundle_id}"` lines
pub(crate) async fn list_apps(g: &mut Inner, include_system: bool) -> Result<(String, Data), Failure> {
    let packages = installed(g, include_system).await?;
    let text = packages.iter().map(|p| format!("{p}\t{p}")).collect::<Vec<_>>().join("\n");
    let apps = packages.into_iter().map(|p| AppData { name: p.clone(), bundle_id: p }).collect();
    Ok((text, Data::Apps { apps }))
}

/// The package `app` names ([`resolve_app`]): a package id as it is; any other name among every package installed.
/// A name not found in the packages kept is looked for once more in a new read (an app installed meanwhile), as
/// the iOS daemon's `resolve_app`
pub(crate) async fn resolve(g: &mut Inner, app: &str) -> Result<String, Failure> {
    if looks_like_package(app) {
        return Ok(app.to_owned());
    }
    let kept = g.apps.all.is_some();
    let found = resolve_app(&installed(g, true).await?, app);
    let found = match found {
        Err(_) if kept => {
            g.apps.all = None;
            resolve_app(&installed(g, true).await?, app)
        }
        found => found,
    };
    found.map_err(Failure::preflight)
}

/// `pkg` when it may go into a shell line as it is ([`is_package_id`]); refused otherwise, nothing sent
fn checked(pkg: String) -> Result<String, Failure> {
    if is_package_id(&pkg) {
        return Ok(pkg);
    }
    Err(Failure::preflight(ictl_l10n::trf!(
        "\"{pkg}\" 不是包名(只能有字母、数字、点和下划线),什么都没做",
        "\"{pkg}\" isn't a package id (letters, digits, dots and underscores only); nothing was done"
    )))
}

/// `word` as one argument of the device's shell, whatever it holds: in single quotes, each quote in it closed,
/// escaped and opened again (as `ictl-android`'s own `sh_quote`)
fn quote(word: &str) -> String {
    format!("'{}'", word.replace('\'', r"'\''"))
}

/// The component [`RESOLVE_ACTIVITY`] (or [`URL_HANDLER`]) prints on its last line (`pkg/.Activity`); `None` when it
/// found none (`No activity found`) or prints something a shell line can't take as it is
fn launcher_activity(out: &str) -> Option<String> {
    let last = out.lines().map(str::trim).rfind(|l| !l.is_empty())?;
    let component = last.contains('/') && last.chars().all(|c| c.is_ascii_alphanumeric() || "._/$".contains(c));
    component.then(|| last.to_owned())
}

/// What a command printed, its output then its errors
fn said(out: &ShellOutput) -> String {
    let (stdout, stderr) = (out.text(), String::from_utf8_lossy(&out.stderr).replace('\r', ""));
    [stdout.trim(), stderr.trim()].into_iter().filter(|t| !t.is_empty()).collect::<Vec<_>>().join("\n")
}

/// What `am start` said when it didn't start anything, and whether anything was: it exits 0 and prints `Error: …`
/// for the refusals it knows (nothing started); another exit code without that says nothing of what it did
fn am_refused(out: &ShellOutput) -> Option<(String, Delivery)> {
    let said = said(out);
    if said.lines().any(|l| l.trim_start().starts_with("Error")) {
        return Some((said, Delivery::NotSent));
    }
    (out.code != 0).then_some((said, Delivery::Unknown))
}

/// How a launch or a link went (the iOS daemon's `Launch`)
#[derive(Debug, PartialEq)]
enum Launch {
    /// The app is in front, and its screen settled
    Foreground,
    /// A system dialog is in front: its text
    Blocked(String),
    /// Not in front within [`LAUNCH_WAIT`]
    Slow,
}

/// The text of the system dialog `owner` shows: the tree's dialog, else its package
async fn dialog_text(dev: &mut Dev, owner: String) -> String {
    let tree = dev.tree().await.ok();
    let dialog = tree.as_ref().and_then(|t| t.alert());
    dialog.and_then(|d| [&d.label, &d.name].into_iter().find(|s| !s.is_empty()).cloned()).unwrap_or(owner)
}

/// Launches `app` (a package id, or a part of one: [`resolve`]) at its activity for the home screen, the phone
/// unlocked first, and waits for it in front: looked at every [`LAUNCH_POLL`] up to [`LAUNCH_WAIT`]. A system dialog
/// in front (a permission prompt: [`oem::OemProfile::dialog_packages`](ictl_android::oem::OemProfile)) is reported
/// in the iOS daemon's words. Returns the text and whether it reports a dialog. The iOS daemon's `launch_app`
pub(crate) async fn launch_app(g: &mut Inner, app: &str) -> Result<(String, bool), Failure> {
    let pkg = checked(resolve(g, app).await?)?;
    ensure_unlocked(g).await?;
    let dialogs = profile(g).dialog_packages.clone();
    let dev = device(g)?;
    let started = Instant::now();
    let found = dev.shell(&format!("{RESOLVE_ACTIVITY} {pkg}"), PM_TIMEOUT).await.map_err(Failure::preflight)?;
    let Some(component) = launcher_activity(&found.text()) else {
        return Err(Failure::preflight(ictl_l10n::trf!(
            "{pkg} 没有可以启动的界面(没装,或者不能从桌面打开)",
            "{pkg} has nothing to launch (it isn't installed, or has no activity for the home screen)"
        )));
    };
    let out = dev.shell(&format!("am start -n {}", quote(&component)), PM_TIMEOUT).await?;
    if let Some((why, delivery)) = am_refused(&out) {
        let said = ictl_l10n::trf!("没能启动 {pkg}:{why}", "Couldn't launch {pkg}: {why}");
        return Err(Failure::action(delivery, FailureStage::Reply, said));
    }
    let r = wait_launched(dev, &pkg, &dialogs, started).await;
    let blocked = matches!(r, Launch::Blocked(_));
    let text = match r {
        Launch::Foreground => ictl_l10n::trf!("已启动 {pkg}", "Launched {pkg}"),
        Launch::Blocked(text) => {
            ictl_l10n::trf!("已启动 {pkg},但{};{TAP_ALERT}", "Launched {pkg}, but {}; {TAP_ALERT_EN}", blocking(&text))
        }
        Launch::Slow => ictl_l10n::trf!(
            "已启动 {pkg},但 8 秒内没到前台(可能启动慢),先截图确认",
            "Launched {pkg}, but it didn't come to the foreground within 8 s (maybe slow to start); check with a screenshot"
        ),
    };
    Ok((text, blocked))
}

/// After `am start`: `pkg` in front, or a dialog of `dialogs` in front, within [`LAUNCH_WAIT`]; a look that fails is
/// no answer (the launch was sent). In front, its screen is let settle ([`settle_launched`]). The iOS daemon's
/// `WdaClient::launch_app` wait
async fn wait_launched(dev: &mut Dev, pkg: &str, dialogs: &[String], started: Instant) -> Launch {
    let deadline = Instant::now() + LAUNCH_WAIT;
    let mut foreground = false;
    while Instant::now() < deadline {
        match dev.foreground().await {
            Ok(Some(a)) if a == pkg => {
                foreground = true;
                break;
            }
            Ok(Some(a)) if dialogs.contains(&a) => return Launch::Blocked(dialog_text(dev, a).await),
            _ => {}
        }
        tokio::time::sleep(LAUNCH_POLL).await;
    }
    if !foreground {
        return match dev.foreground().await {
            Ok(Some(a)) if dialogs.contains(&a) => Launch::Blocked(dialog_text(dev, a).await),
            _ => Launch::Slow,
        };
    }
    settle_launched(dev, started).await;
    Launch::Foreground
}

/// An app just in front is still drawing, and a tap right away is lost (regression case #13): waits until its screen
/// shows something, at most [`LAUNCH_WAIT`] (8 s) since `started` (the launch), then for two reads that agree, at most
/// [`SETTLE_LAUNCHED`] more within those 8 s, and for [`LAUNCH_MIN`] since the launch. The iOS daemon's
/// `settle_launched`, but for a screen with no element: a cold start shows an empty window first (seconds on a slow
/// device), and two reads of it agree though nothing is drawn yet; it isn't settled (WDA's own reads wait for the app
/// to be idle, the agent's don't). The cost: an app that never shows an element answers about 8 s after the launch
async fn settle_launched(dev: &mut Dev, started: Instant) {
    let drawn_by = started + LAUNCH_WAIT;
    let mut deadline = Instant::now() + SETTLE_LAUNCHED;
    let mut prev = None;
    while Instant::now() < deadline {
        let cur = dev.tree().await.ok();
        if cur.as_ref().is_some_and(|t| t.elements.is_empty()) {
            // nothing drawn yet: settling starts once something is
            deadline = deadline.max((Instant::now() + SETTLE_LAUNCHED).min(drawn_by));
            prev = None;
        } else if let (Some(c), Some(p)) = (&cur, &prev)
            && c.close_to(p, 0)
        {
            break;
        } else {
            prev = cur;
        }
        tokio::time::sleep(SETTLE_POLL).await;
    }
    if let Some(left) = LAUNCH_MIN.checked_sub(started.elapsed()) {
        tokio::time::sleep(left).await;
    }
}

/// Stops `app` ([`resolve`]) with `am force-stop`, the phone unlocked first, then waits for another window to have
/// the focus, at most [`TERMINATE_WAIT`]: right after the stop no window may have it yet (the home screen takes it a
/// moment later), and a look then would find nothing in front. The iOS daemon's `terminate_app` (WDA answers once the
/// app is gone), its words; the app was stopped either way
pub(crate) async fn terminate_app(g: &mut Inner, app: &str) -> Result<String, Failure> {
    let pkg = checked(resolve(g, app).await?)?;
    ensure_unlocked(g).await?;
    let dev = device(g)?;
    let out = dev.shell(&format!("am force-stop {pkg}"), PM_TIMEOUT).await?;
    if out.code != 0 {
        return Err(Failure::msg(ictl_l10n::trf!(
            "没能结束 {pkg}:`am force-stop` 以 {} 退出",
            "Couldn't terminate {pkg}: `am force-stop` exited with {}",
            out.code
        )));
    }
    let deadline = Instant::now() + TERMINATE_WAIT;
    while Instant::now() < deadline {
        if matches!(dev.foreground().await, Ok(Some(front)) if front != pkg) {
            break;
        }
        tokio::time::sleep(TERMINATE_POLL).await;
    }
    Ok(ictl_l10n::trf!("已结束 {pkg}", "Terminated {pkg}"))
}

/// The app that opens `url` on this phone, as [`open_url`]'s `VIEW` intent would (ruling R16): the package of the
/// component [`URL_HANDLER`] prints on its last line. `Ok(None)` when the phone says no app is known: none opens it,
/// the system's chooser would ask which one (`android/com.android.internal.app.ResolverActivity`: the system's
/// package, never an app that opens one), or the look-up printed nothing usable. `Err` when the phone can't be asked
/// (no agent, the command didn't run): nothing was sent. A look only: nothing is opened
pub(crate) async fn url_handler(g: &mut Inner, url: &str) -> Result<Option<String>, Failure> {
    let cmd = format!("{URL_HANDLER} {}", quote(url));
    let out = device(g)?.shell(&cmd, PM_TIMEOUT).await.map_err(|f| Failure::preflight(f.message))?;
    if out.code != 0 {
        return Ok(None);
    }
    let Some(component) = launcher_activity(&out.text()) else { return Ok(None) };
    let pkg = component.split_once('/').map_or("", |(pkg, _)| pkg);
    Ok((pkg != SYSTEM && is_package_id(pkg)).then(|| pkg.to_owned()))
}

/// Opens `url` (a web address or an app's link) with a `VIEW` intent, the url one quoted argument, the phone unlocked
/// first. Then waits up to [`LAUNCH_WAIT`] for the app that opens it: another app than the one in front before, the
/// same at two looks in a row; or the one in front still there after [`SAME_APP_AFTER`] (it opened the link itself).
/// The home screen is no app opening it; a system dialog in front (a chooser, a permission) is reported. The iOS
/// daemon's `open_url`, its words
pub(crate) async fn open_url(g: &mut Inner, url: &str) -> Result<(String, bool), Failure> {
    ensure_unlocked(g).await?;
    let p = profile(g);
    let (dialogs, launchers) = (p.dialog_packages.clone(), p.launcher_packages.clone());
    let dev = device(g)?;
    let started = Instant::now();
    let before = dev.foreground().await.ok().flatten().unwrap_or_default();
    let out = dev.shell(&format!("am start -a android.intent.action.VIEW -d {}", quote(url)), PM_TIMEOUT).await?;
    if let Some((why, delivery)) = am_refused(&out) {
        let said = ictl_l10n::trf!("没能打开 {url}:{why}", "Couldn't open {url}: {why}");
        return Err(Failure::action(delivery, FailureStage::Reply, said));
    }
    let deadline = started + LAUNCH_WAIT;
    // the same app at two looks in a row: an app starting may show another's window for an instant
    let mut last = String::new();
    let (r, app) = loop {
        tokio::time::sleep(OPEN_POLL).await;
        let waited = started.elapsed() >= SAME_APP_AFTER;
        let now = dev.foreground().await.ok().flatten();
        let steady = now.as_deref().is_some_and(|a| a == last);
        if let Some(a) = &now {
            last.clone_from(a);
        }
        match now {
            Some(a) if dialogs.contains(&a) => {
                if waited {
                    break (Launch::Blocked(dialog_text(dev, a.clone()).await), a);
                }
            }
            Some(a) if launchers.contains(&a) => {}
            Some(a) if (a != before && steady) || (a == before && waited) => {
                settle_launched(dev, started).await;
                break (Launch::Foreground, a);
            }
            _ => {}
        }
        if Instant::now() >= deadline {
            break (Launch::Slow, dev.foreground().await.ok().flatten().unwrap_or_default());
        }
    };
    let blocked = matches!(r, Launch::Blocked(_));
    let text = match r {
        Launch::Foreground => ictl_l10n::trf!("已打开 {url}(前台 {app})", "Opened {url} (foreground {app})"),
        Launch::Blocked(text) => {
            ictl_l10n::trf!("已打开 {url},但{};{TAP_ALERT}", "Opened {url}, but {}; {TAP_ALERT_EN}", blocking(&text))
        }
        Launch::Slow => ictl_l10n::trf!(
            "已打开 {url},但 8 秒内没有 App 到前台(前台还是 {app}),先截图确认",
            "Opened {url}, but no app came to the foreground within 8 s (still {app}); check with a screenshot"
        ),
    };
    Ok((text, blocked))
}

/// The iOS daemon's words for an APK that isn't on this machine (`ictl-daemon/src/devtools.rs` `install_app`)
pub(crate) fn missing_apk(path: &str) -> Option<String> {
    (!Path::new(path).exists()).then(|| {
        ictl_l10n::trf!(
            "找不到 {path}(路径要在运行守护进程的机器上)",
            "{path} not found (the path is on the machine that runs the daemon)"
        )
    })
}

/// The package to uninstall for `app` ([`crate::apps::uninstall_target`]), among the packages read again first
/// through `remote` (the agent isn't needed): an app installed a moment ago is found. They are kept for the next
/// look. As the iOS daemon's `uninstall_target_of`
pub(crate) async fn uninstall_target(g: &mut Inner, remote: &Remote, app: &str) -> Result<String, Failure> {
    g.apps = Installed::default();
    let all = package_list(LIST_PACKAGES, &remote.shell(LIST_PACKAGES, PM_TIMEOUT).await?)?;
    g.apps.all = Some(all.clone());
    checked(crate::apps::uninstall_target(&all, app).map_err(Failure::preflight)?)
}

/// The device as install and uninstall reach it, without the device lock nor the agent: adb, on the connection of the
/// device controlled ([`Conn::target`]: its transport id when adb gave one). In this crate's tests, the daemon's
/// `FakeRemote`, but for the test of [`Remote::adb`] itself, which reaches the fake adb server alone
#[derive(Clone)]
pub(crate) enum Remote {
    Adb {
        adb: Adb,
        target: AdbTarget,
    },
    #[cfg(test)]
    Fake(Arc<FakeRemote>),
}

impl Remote {
    /// adb, on `conn`: by its transport id when adb gave one, so a serial reused by another device (an emulator
    /// started again on the same port) gets nothing meant for this one
    pub(crate) fn adb(adb: Adb, conn: &Conn) -> Self {
        Remote::Adb { adb, target: conn.target() }
    }

    /// `cmd` in the device's shell, given up after `timeout`
    pub(crate) async fn shell(&self, cmd: &str, timeout: Duration) -> Result<ShellOutput, Failure> {
        match self {
            Remote::Adb { adb, target } => adb.shell(target, cmd, timeout).await.map_err(|e| shell_failure(cmd, e)),
            #[cfg(test)]
            Remote::Fake(f) => Ok(f.shell(cmd)),
        }
    }

    /// `pm`'s refusal in its own words, as [`AndroidOps::install`]
    pub(crate) async fn install(&self, apk: &Path) -> Result<(), Failure> {
        match self {
            Remote::Adb { adb, target } => adb.install(target, apk).await.map_err(|e| match e {
                AdbError::Failed(text) => Failure::msg(text),
                other => Failure::msg(other),
            }),
            #[cfg(test)]
            Remote::Fake(f) => f.install(apk).await,
        }
    }
}

/// A shell command that did not complete, as `ictl-android`'s own `shell_failure` says it: the adb server refusing
/// the stream is before the command started; anything later (a timeout too) may have run it
fn shell_failure(cmd: &str, e: AdbError) -> Failure {
    let message = ictl_l10n::trf!(
        "设备上的命令 `{cmd}` 没有完成：{e}",
        "The command `{cmd}` did not complete on the device: {e}"
    );
    match e {
        AdbError::NotRunning | AdbError::Failed(_) => {
            Failure::action(Delivery::NotSent, FailureStage::Connect, message)
        }
        AdbError::Io(_) | AdbError::Protocol(_) => Failure::action(Delivery::Unknown, FailureStage::Reply, message),
    }
}

/// What install and uninstall reach in this crate's tests ([`Daemon::fake_remote`]): every call recorded, as
/// [`ictl_android::fake::FakeDevice`] records them; an install ends once [`Self::gate`] is free
#[cfg(test)]
#[derive(Default)]
pub(crate) struct FakeRemote {
    /// `install(path)`, `shell(cmd)`, in call order
    pub(crate) ops: std::sync::Mutex<Vec<String>>,
    /// Held by a test, an install doesn't end
    pub(crate) gate: Arc<tokio::sync::Mutex<()>>,
    /// What a shell command prints: the first `(prefix, output)` whose prefix starts it, else `Success`
    pub(crate) outputs: std::sync::Mutex<Vec<(String, ShellOutput)>>,
}

#[cfg(test)]
impl FakeRemote {
    fn shell(&self, cmd: &str) -> ShellOutput {
        self.ops.lock().unwrap().push(format!("shell({cmd})"));
        let outputs = self.outputs.lock().unwrap();
        let out = outputs.iter().find(|(prefix, _)| cmd.starts_with(prefix.as_str())).map(|(_, out)| out.clone());
        out.unwrap_or_else(|| ictl_android::fake::stdout("Success\n"))
    }

    async fn install(&self, apk: &Path) -> Result<(), Failure> {
        self.ops.lock().unwrap().push(format!("install({})", apk.display()));
        let _ends = self.gate.lock().await;
        Ok(())
    }
}

impl Daemon {
    /// How install and uninstall reach the device controlled without the device lock ([`Remote`]), and the connection
    /// that is. adb alone is enough, as the iOS daemon installs without WDA: whatever the agent's state
    pub(crate) fn remote(&self, g: &Inner) -> Result<(Remote, Conn), Failure> {
        let Some(c) = &g.current else {
            return Err(Failure::preflight(ictl_l10n::trf!(
                "没有在控制的设备({}),什么都没做",
                "No device is controlled ({}); nothing was done",
                describe_state(&g.state)
            )));
        };
        let conn = Conn::of(c);
        #[cfg(not(test))]
        let remote = Remote::adb(self.cfg.adb.clone(), &conn);
        #[cfg(test)]
        let remote = Remote::Fake(Arc::clone(&self.fake_remote));
        Ok((remote, conn))
    }

    /// Installs the APK at `path` (on this machine; [`missing_apk`] checked) on `conn`, without the device lock:
    /// installs queue among themselves alone. While it runs, the maker's installer asking to confirm (MIUI's "Install
    /// via USB", [`oem::OemProfile::install_confirm_packages`](ictl_android::oem::OemProfile)) is reported as a system
    /// alert in the way, at once; the install goes on behind the answer. The packages kept are read again once it
    /// ends. `work`: counted until the install ends ([`crate::select::Apart`]). Returns the text and whether it reports a
    /// dialog. The iOS daemon's `install_app`, its words
    pub(crate) async fn install_app(
        self: &Arc<Self>,
        remote: Remote,
        conn: Conn,
        path: &str,
        work: ApartWork,
    ) -> Result<(String, bool), Failure> {
        let queued = Arc::clone(&self.installing).lock_owned().await;
        // on a task of its own: it ends, and the packages kept are forgotten, even when the caller goes away or a
        // dialog stops the wait
        let (d, apk, on) = (Arc::clone(self), PathBuf::from(path), conn.clone());
        let mut install = tokio::spawn(ictl_l10n::scope(ictl_l10n::lang(), async move {
            let r = remote.install(&apk).await;
            d.forget_installed(&on).await;
            drop(queued);
            drop(work);
            r
        }));
        loop {
            tokio::select! {
                r = &mut install => {
                    let r = r.unwrap_or_else(|e| Err(Failure::msg(e)));
                    return r.map(|()| (ictl_l10n::trf!("已安装 {path}", "Installed {path}"), false));
                }
                () = tokio::time::sleep(CONFIRM_POLL) => {}
            }
            let Some(text) = self.install_confirm(&conn).await else { continue };
            // the answer comes later: what the install came to is in the log
            let apk = path.to_owned();
            tokio::spawn(async move {
                match install.await.unwrap_or_else(|e| Err(Failure::msg(e))) {
                    Ok(()) => tracing::info!("{}", ictl_l10n::log_trf!("已安装 {apk}", "Installed {apk}")),
                    Err(e) => tracing::warn!(
                        "{}",
                        ictl_l10n::log_trf!("安装 {apk} 失败：{e}", "Installing {apk} failed: {e}")
                    ),
                }
            });
            return Ok((
                ictl_l10n::trf!(
                    "正在安装 {path},但{};{TAP_ALERT}(点了之后安装会继续,装好后用 iphone_list_apps 确认)",
                    "Installing {path}, but {}; {TAP_ALERT_EN} (the install goes on once it is answered; check with iphone_list_apps)",
                    blocking(&text)
                ),
                true,
            ));
        }
    }

    /// The text of the maker's installer asking to confirm an install, when it is in front on `conn`. Not looked at
    /// while a request holds the device: next time. Without the agent it can't be looked at: the install goes on
    /// unwatched
    async fn install_confirm(&self, conn: &Conn) -> Option<String> {
        let mut g = self.inner.try_lock().ok()?;
        if g.current.as_ref().map(Conn::of).as_ref() != Some(conn) {
            return None;
        }
        let confirm = &profile(&g).install_confirm_packages;
        let Some(dev) = g.surface() else {
            tracing::debug!(
                "{}",
                ictl_l10n::log_tr!(
                    "UiAutomator2 代理不可用，看不到安装时要确认的对话框",
                    "The UiAutomator2 agent is unavailable: a dialog asking to confirm the install can't be seen"
                )
            );
            return None;
        };
        let owner = dev.foreground().await.ok()??;
        if !confirm.contains(&owner) {
            return None;
        }
        Some(dialog_text(dev, owner).await)
    }

    /// Uninstalls `package` ([`uninstall_target`]) on `conn` with `pm uninstall`, without the device lock. What was
    /// read of the screen and the packages kept are forgotten. The iOS daemon's words
    pub(crate) async fn uninstall_app(&self, remote: Remote, conn: Conn, package: &str) -> Result<String, Failure> {
        let out = remote.shell(&format!("pm uninstall {package}"), UNINSTALL_TIMEOUT).await;
        let mut g = self.inner.lock().await;
        if g.current.as_ref().map(Conn::of).as_ref() == Some(&conn) {
            g.apps = Installed::default();
            g.cache = Caches::default();
        }
        drop(g);
        let out = out?;
        let said = said(&out);
        if !said.contains("Success") {
            return Err(Failure::msg(if said.is_empty() {
                ictl_l10n::trf!(
                    "pm uninstall 没有输出(退出码 {})",
                    "pm uninstall printed nothing (exit code {})",
                    out.code
                )
            } else {
                said
            }));
        }
        Ok(ictl_l10n::trf!("已卸载 {package}", "Uninstalled {package}"))
    }

    /// After an install on `conn`: the packages kept are read again at the next look
    async fn forget_installed(&self, conn: &Conn) {
        let mut g = self.inner.lock().await;
        if g.current.as_ref().map(Conn::of).as_ref() == Some(conn) {
            g.apps = Installed::default();
        }
    }
}
