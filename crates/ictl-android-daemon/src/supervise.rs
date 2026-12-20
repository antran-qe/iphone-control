//! The UiAutomator2 agent on the device controlled: started, checked every round, and started again when it stops
//! working, as the iOS daemon keeps WDA running (`ictl-daemon/src/supervise/wda.rs`, `machine.rs`).
//!
//! A start (install the agent when the device doesn't hold these APKs, start it, wait until it answers, open the
//! surface: half a minute and more) runs in a task of its own, outside the device lock, so `Request::Daemon` and
//! `Request::Status` keep answering. A later round takes its result, and only for the device it was made for, reached
//! the same way (serial and adb transport): anything else is dropped.
//!
//! The agent keeps one session at a time: a session opened by another client makes the surface's unknown to the agent.
//! So the health check goes through the surface's own session ([`AndroidSurface::alive`]), and nothing else may open
//! one.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ictl_android::adb::{Adb, ShellChild};
use ictl_android::agent;
use ictl_android::identity::{self, DeviceId};
use ictl_android::ops::AndroidOps;
use ictl_android::surface::AndroidSurface;
use ictl_android::u2::U2Client;
use ictl_protocol::{DeviceState, env};
use tokio::task::JoinHandle;

use crate::core::{Current, Daemon, Inner};

/// How often the supervision round runs, as the iOS daemon's (`ictl-daemon/src/core.rs` `TICK`); adb's device
/// tracking wakes it sooner
pub const TICK: Duration = Duration::from_secs(10);
/// The wait after the first start that failed, doubling up to [`BACKOFF_MAX`] (`ictl-daemon/src/machine.rs`)
pub const BACKOFF_START: Duration = Duration::from_secs(60);
pub const BACKOFF_MAX: Duration = Duration::from_secs(300);
/// Health checks failed in a row before the agent is started again: one slow answer doesn't restart it
/// (`ictl-daemon/src/machine.rs` `Misses::LIMIT`)
pub const MISSES_LIMIT: u32 = 3;
/// How long a started agent has to answer `/status` ready
pub const AGENT_READY_WAIT: Duration = Duration::from_secs(30);

/// What the round found of the agent
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Health {
    /// Running, and it works ([`agent::alive`])
    Ready,
    /// Running, and this check failed
    Missed,
    /// Not running: never started on this device, or its start failed
    NotRunning,
}

/// What the round does about the agent
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentAction {
    None,
    /// Start it: there is none
    Start,
    /// Start it again: the one running stopped working
    Restart,
}

/// When the agent is started, as a pure state machine on the round's time and what it found. A healthy agent is
/// never restarted; [`MISSES_LIMIT`] failed checks in a row restart it; starts that don't bring it up are tried again
/// [`BACKOFF_START`] after the one before, doubling up to [`BACKOFF_MAX`]; an agent that works starts that over
#[derive(Debug, Default)]
pub struct AgentMachine {
    /// Failed health checks in a row
    misses: u32,
    /// Starts since the agent last worked
    tries: u32,
    /// The earliest the next start may be
    next_start: Option<Instant>,
}

impl AgentMachine {
    pub fn on_tick(&mut self, now: Instant, health: Health) -> AgentAction {
        match health {
            Health::Ready => {
                *self = Self::default();
                AgentAction::None
            }
            Health::Missed => {
                self.misses += 1;
                if self.misses < MISSES_LIMIT {
                    return AgentAction::None;
                }
                self.tried(now);
                AgentAction::Restart
            }
            Health::NotRunning => {
                self.misses = 0;
                if self.next_start.is_some_and(|at| now < at) {
                    return AgentAction::None;
                }
                self.tried(now);
                AgentAction::Start
            }
        }
    }

    /// A start now: should it not bring the agent up, the next is [`backoff`] later
    fn tried(&mut self, now: Instant) {
        self.misses = 0;
        self.next_start = Some(now + backoff(self.tries));
        self.tries = self.tries.saturating_add(1);
    }
}

/// The wait after the `tries`-th start (from 0) before the next: 60, 120, 240, 300, 300… s
fn backoff(tries: u32) -> Duration {
    BACKOFF_START.saturating_mul(1 << tries.min(3)).min(BACKOFF_MAX)
}

/// Why the agent couldn't be installed when one of its APKs isn't there: the path, and the variables that set it.
/// `None` when both files are there
pub(crate) fn missing_apk(server: &Path, test: &Path) -> Option<String> {
    let path = [server, test].into_iter().find(|p| !p.is_file())?.display();
    let (server_var, test_var) = (env::U2_SERVER_APK, env::U2_TEST_APK);
    Some(ictl_l10n::trf!(
        "找不到代理 APK：{path}；请设置 {server_var}/{test_var}",
        "Agent APK not found at {path}; set {server_var}/{test_var}"
    ))
}

/// How the agent was reached when it was started: the device, its serial and adb's transport. An agent (and its
/// surface) belongs to that connection alone
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Conn {
    id: DeviceId,
    serial: String,
    transport_id: Option<u64>,
}

impl Conn {
    pub(crate) fn of(c: &Current) -> Self {
        Self { id: c.id.clone(), serial: c.serial.clone(), transport_id: c.transport_id }
    }
}

/// What a start gives: the surface, in the agent's session, and the shell the agent runs in
pub(crate) struct Started {
    pub(crate) surface: AndroidSurface,
    pub(crate) child: ShellChild,
}

type Boxed<T> = Pin<Box<dyn Future<Output = T> + Send>>;

/// How the agent is started on a serial, with the APKs: [`bring_up`], or a test's stand-in
pub(crate) type Launch = Arc<dyn Fn(Adb, String, (PathBuf, PathBuf)) -> Boxed<Result<Started, String>> + Send + Sync>;

/// The real start: [`bring_up`]
pub(crate) fn real_launch() -> Launch {
    Arc::new(|adb, serial, apks| Box::pin(bring_up(adb, serial, apks)))
}

/// The agent running on the device controlled
pub(crate) struct Agent {
    conn: Conn,
    surface: AndroidSurface,
    /// Reads the agent's shell until it ends (`am instrument` says why in its last lines)
    drain: JoinHandle<()>,
}

impl Drop for Agent {
    fn drop(&mut self) {
        // the shell goes, the agent stays (stopping it is `am force-stop`, which the next start does)
        self.drain.abort();
    }
}

/// A start under way
struct Starting {
    conn: Conn,
    task: JoinHandle<Result<Started, String>>,
}

impl Drop for Starting {
    fn drop(&mut self) {
        // its device is gone or isn't this instance's any more: nothing more is done on it
        self.task.abort();
    }
}

/// The agent's supervision, kept with the device ([`Inner`])
#[derive(Default)]
pub(crate) struct Supervisor {
    machine: AgentMachine,
    running: Option<Agent>,
    starting: Option<Starting>,
}

impl Supervisor {
    /// The device changed, or is gone: what was known of its agent goes, a start under way is stopped, and the next
    /// device's agent is started at once
    pub(crate) fn reset(&mut self) {
        *self = Self::default();
    }

    /// Whether an agent runs (and worked at the last check)
    pub(crate) fn running(&self) -> bool {
        self.running.is_some()
    }
}

impl Inner {
    /// The surface of the agent on the device controlled now. `None` without one, or when it was made for another
    /// connection than the one the device is reached by now (another device on that serial, the same one connected
    /// again): what it would send could land elsewhere
    #[cfg_attr(not(test), expect(dead_code, reason = "the tools (D6 on) borrow it"))]
    pub(crate) fn surface(&mut self) -> Option<&mut AndroidSurface> {
        let conn = Conn::of(self.current.as_ref()?);
        self.agent.running.as_mut().filter(|a| a.conn == conn).map(|a| &mut a.surface)
    }
}

impl Daemon {
    /// The agent of the device controlled: takes a start's result, checks the one running, and starts one when
    /// [`AgentMachine`] says to. Only while the device is controlled (`WdaStarting` or `Ready`)
    pub(crate) async fn supervise(&self, g: &mut Inner) {
        let Some(current) = g.current.as_ref() else { return };
        if !matches!(g.state, DeviceState::WdaStarting { .. } | DeviceState::Ready) {
            return;
        }
        let conn = Conn::of(current);
        let health = match &g.agent.starting {
            Some(s) if !s.task.is_finished() => return,
            Some(_) => self.take_start(g, &conn).await,
            None => match &g.agent.running {
                Some(a) if a.conn == conn => {
                    if a.surface.alive().await {
                        Health::Ready
                    } else {
                        Health::Missed
                    }
                }
                _ => {
                    g.agent.running = None;
                    Health::NotRunning
                }
            },
        };
        match g.agent.machine.on_tick(Instant::now(), health) {
            AgentAction::None => {}
            AgentAction::Start => self.spawn_start(g, conn),
            AgentAction::Restart => {
                tracing::warn!(
                    "{}",
                    ictl_l10n::log_trf!(
                        "UiAutomator2 代理连续 {} 次检查都不能用，重新启动",
                        "The UiAutomator2 agent failed {} checks in a row, starting it again",
                        MISSES_LIMIT
                    )
                );
                g.agent.running = None;
                self.spawn_start(g, conn);
            }
        }
        match health {
            Health::Ready if g.agent.running.is_some() => g.state = DeviceState::Ready,
            Health::Missed => tracing::debug!("the agent's health check failed"),
            _ => {}
        }
    }

    /// The result of the start that finished, as health: the agent it brought up when it was made for `conn` and
    /// the device on it is the one controlled, else none (its error the state's)
    async fn take_start(&self, g: &mut Inner, conn: &Conn) -> Health {
        let Some(mut s) = g.agent.starting.take() else { return Health::NotRunning };
        let outcome =
            (&mut s.task).await.unwrap_or_else(|e| Err(ictl_l10n::trf!("启动任务异常：{e}", "Start task failed: {e}")));
        if s.conn != *conn {
            tracing::debug!("dropped the agent started on {}: the device is reached another way now", s.conn.serial);
            return Health::NotRunning;
        }
        let started = outcome.and_then(|started| {
            // the device on the serial when the surface was opened: the one controlled, or nothing is sent to it
            match identity::device_id(started.surface.device_props(), &conn.serial) {
                Ok(id) if id == conn.id => Ok(started),
                Ok(id) => Err(ictl_l10n::trf!(
                    "{} 上现在是另一台设备（{id}）",
                    "{} is another device now ({id})",
                    conn.serial
                )),
                Err(e) => Err(e),
            }
        });
        match started {
            Ok(Started { surface, mut child }) => {
                tracing::info!("{}", ictl_l10n::log_tr!("UiAutomator2 代理已就绪", "The UiAutomator2 agent is ready"));
                let wake = self.wake.clone();
                let drain = tokio::spawn(async move {
                    let exit = child.wait().await;
                    tracing::info!(
                        "{}",
                        ictl_l10n::log_trf!(
                            "代理的 shell 结束了（{exit:?}）：{}",
                            "The agent's shell ended ({exit:?}): {}",
                            child.output_tail()
                        )
                    );
                    // checked now rather than at the next round
                    wake.notify_one();
                });
                g.agent.running = Some(Agent { conn: conn.clone(), surface, drain });
                Health::Ready
            }
            Err(e) => {
                tracing::warn!(
                    "{}",
                    ictl_l10n::log_trf!(
                        "UiAutomator2 代理启动失败：{e}",
                        "The UiAutomator2 agent failed to start: {e}"
                    )
                );
                g.state = DeviceState::WdaStarting { last_error: Some(e) };
                Health::NotRunning
            }
        }
    }

    /// Starts the agent on `conn` in a task of its own; a later round takes its result ([`Self::take_start`]). The
    /// round is woken when it is done
    fn spawn_start(&self, g: &mut Inner, conn: Conn) {
        // an update takes the maintenance lease: nothing is started under it
        let Ok(maintenance) = self.cfg.maintenance_shared() else { return };
        g.state = DeviceState::WdaStarting { last_error: None };
        let android = g.current.as_ref().and_then(|c| c.props.get("ro.build.version.release")).cloned();
        tracing::info!(
            "{}",
            ictl_l10n::log_trf!(
                "在 {}（Android {}）上启动 UiAutomator2 代理",
                "Starting the UiAutomator2 agent on {} (Android {})",
                conn.serial,
                android.as_deref().unwrap_or("?")
            )
        );
        let launch = (self.launch)(self.cfg.adb.clone(), conn.serial.clone(), self.cfg.agent_apks.clone());
        let wake = self.wake.clone();
        let task = tokio::spawn(async move {
            let _maintenance = maintenance;
            let r = launch.await;
            wake.notify_one();
            r
        });
        g.agent.starting = Some(Starting { conn, task });
    }
}

/// Installs the agent when the device doesn't hold these APKs (their hashes, [`agent::ensure_installed`]), starts it,
/// waits until it answers and opens the surface, which opens the agent's session: a session before the first health
/// check, without which a healthy agent is taken for dead
async fn bring_up(adb: Adb, serial: String, (server, test): (PathBuf, PathBuf)) -> Result<Started, String> {
    match agent::ensure_installed(&adb, &serial, &server, &test).await {
        Ok(true) => tracing::info!(
            "{}",
            ictl_l10n::log_trf!(
                "已安装 UiAutomator2 代理 {}",
                "Installed the UiAutomator2 agent {}",
                agent::AGENT_VERSION
            )
        ),
        Ok(false) => {}
        Err(e) => {
            return Err(missing_apk(&server, &test).unwrap_or_else(|| {
                ictl_l10n::trf!("安装 UiAutomator2 代理失败：{e}", "Installing the UiAutomator2 agent failed: {e}")
            }));
        }
    }
    let mut child = agent::start(&adb, &serial).await.map_err(|e| {
        ictl_l10n::trf!("启动 UiAutomator2 代理失败：{e}", "Starting the UiAutomator2 agent failed: {e}")
    })?;
    let client = U2Client::new(adb.clone(), serial.clone());
    // an agent that exits while it is waited for says why
    let ready = tokio::select! {
        r = agent::wait_ready(&client, AGENT_READY_WAIT) => r.map(|_| ()).map_err(|e| e.to_string()),
        exit = child.wait() => Err(ictl_l10n::trf!(
            "代理退出了（{exit:?}）：{}",
            "the agent exited ({exit:?}): {}",
            child.output_tail()
        )),
    };
    ready.map_err(|e| {
        ictl_l10n::trf!("UiAutomator2 代理没有就绪：{e}", "The UiAutomator2 agent didn't get ready: {e}")
    })?;
    let surface = AndroidSurface::connect(adb, serial).await?;
    Ok(Started { surface, child })
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: Duration = Duration::from_secs(1);

    #[test]
    fn the_constants_are_the_ios_daemons() {
        assert_eq!((TICK, BACKOFF_START, BACKOFF_MAX), (10 * S, 60 * S, 300 * S));
        assert_eq!((MISSES_LIMIT, AGENT_READY_WAIT), (3, 30 * S));
    }

    #[test]
    fn the_first_round_starts_the_agent() {
        let mut m = AgentMachine::default();
        assert_eq!(m.on_tick(Instant::now(), Health::NotRunning), AgentAction::Start);
    }

    /// Carry C7: a healthy agent is never restarted
    #[test]
    fn healthy_agent_is_never_restarted() {
        let t = Instant::now();
        let mut m = AgentMachine::default();
        assert_eq!(m.on_tick(t, Health::NotRunning), AgentAction::Start);
        for i in 1..=100 {
            assert_eq!(m.on_tick(t + TICK * i, Health::Ready), AgentAction::None, "tick {i}");
        }
    }

    #[test]
    fn three_misses_restart() {
        let t = Instant::now();
        let mut m = AgentMachine::default();
        m.on_tick(t, Health::NotRunning);
        let mut at = t;
        let mut tick = |m: &mut AgentMachine, h| {
            at += TICK;
            m.on_tick(at, h)
        };
        assert_eq!(tick(&mut m, Health::Ready), AgentAction::None);
        assert_eq!(tick(&mut m, Health::Missed), AgentAction::None);
        assert_eq!(tick(&mut m, Health::Missed), AgentAction::None);
        assert_eq!(tick(&mut m, Health::Ready), AgentAction::None, "an answer clears the count");
        assert_eq!(tick(&mut m, Health::Missed), AgentAction::None);
        assert_eq!(tick(&mut m, Health::Missed), AgentAction::None);
        assert_eq!(tick(&mut m, Health::Missed), AgentAction::Restart);
        // and counts again from there
        assert_eq!(tick(&mut m, Health::Ready), AgentAction::None);
        assert_eq!(tick(&mut m, Health::Missed), AgentAction::None);
    }

    #[test]
    fn start_failures_back_off() {
        let t = Instant::now();
        let mut m = AgentMachine::default();
        let starts: Vec<Duration> = (0..200u32)
            .map(|i| TICK * i)
            .filter(|&at| m.on_tick(t + at, Health::NotRunning) == AgentAction::Start)
            .collect();
        let gaps: Vec<u64> = starts.windows(2).map(|w| (w[1] - w[0]).as_secs()).collect();
        assert_eq!(starts[0], Duration::ZERO);
        assert_eq!(gaps[..5], [60, 120, 240, 300, 300]);
        assert!(gaps[5..].iter().all(|&g| g == 300), "{gaps:?}");
        // an agent that worked starts the waits over
        let now = t + TICK * 200;
        assert_eq!(m.on_tick(now, Health::Ready), AgentAction::None);
        for i in 1..=3 {
            m.on_tick(now + TICK * i, Health::Missed);
        }
        let restarted = now + TICK * 3;
        assert_eq!(m.on_tick(restarted + 50 * S, Health::NotRunning), AgentAction::None);
        assert_eq!(m.on_tick(restarted + 60 * S, Health::NotRunning), AgentAction::Start);
    }

    #[test]
    fn missing_apk_reports_path() {
        let tmp = tempfile::tempdir().unwrap();
        let (server, test) = (tmp.path().join("server.apk"), tmp.path().join("test.apk"));
        std::fs::write(&server, b"apk").unwrap();
        let en = ictl_l10n::with_lang(ictl_l10n::Lang::En, || missing_apk(&server, &test)).unwrap();
        assert_eq!(
            en,
            format!("Agent APK not found at {}; set {}/{}", test.display(), env::U2_SERVER_APK, env::U2_TEST_APK)
        );
        let zh = ictl_l10n::with_lang(ictl_l10n::Lang::Zh, || missing_apk(&server, &test)).unwrap();
        assert!(zh.contains(&test.display().to_string()) && zh.contains(env::U2_TEST_APK), "{zh}");
        std::fs::write(&test, b"apk").unwrap();
        assert_eq!(missing_apk(&server, &test), None);
        std::fs::remove_file(&server).unwrap();
        assert!(missing_apk(&server, &test).unwrap().contains(&server.display().to_string()));
    }
}
