//! The UiAutomator2 agent on the device controlled: started, checked every round, and started again when it stops
//! working, as the iOS daemon keeps WDA running (`ictl-daemon/src/supervise/wda.rs`, `machine.rs`).
//!
//! The agent runs on one connection (`Current::serial`) and stays there while it is listed: a cable plugged in or
//! pulled out moves only where reads go (`Inner::route_reads`). A shell that ends is an agent gone, started again at
//! once after a check passed since its start; before one did, it is a lost agent, started again with growing waits and
//! counted toward the agent-down alert ([`AgentMachine::shell_ended`]).
//!
//! A start (install the agent when the device doesn't hold these APKs, start it, wait until it answers, open the
//! surface: half a minute and more) runs in a task of its own, outside the device lock, so `Request::Daemon` and
//! `Request::Status` keep answering. A later round takes its result, and only for the device it was made for, reached
//! on the same connection (serial and adb transport): anything else is dropped.
//!
//! The agent keeps one session at a time: a session opened by another client makes the surface's unknown to the agent.
//! So the health check goes through the surface's own session ([`AndroidSurface::alive`]), and nothing else may open
//! one.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use ictl_android::adb::{Adb, AdbTarget, ShellChild};
use ictl_android::agent;
use ictl_android::identity::{self, DeviceId};
use ictl_android::ops::AndroidOps;
use ictl_android::surface::AndroidSurface;
use ictl_android::u2::U2Client;
use ictl_protocol::{DeviceState, env};
use tokio::sync::Notify;
use tokio::task::JoinHandle;

use crate::core::{Current, Daemon, Inner};
use crate::dev::Dev;
use crate::mjpeg::MjpegRoute;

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

/// When the agent is started, as a pure state machine on the round's time and what it found:
/// - a healthy agent is never restarted;
/// - [`MISSES_LIMIT`] failed checks in a row, over at least two rounds' time ([`TICK`]), are a loss: the agent is
///   restarted at once the first time, then [`BACKOFF_START`] after the loss, doubling up to [`BACKOFF_MAX`];
/// - a start that fails is tried again [`BACKOFF_START`] after its failure, doubling up to [`BACKOFF_MAX`];
/// - only a check that passes starts the waits over. A start that brings the agent up ([`Self::started`]) proves
///   `/status` and a session, not that it reads the screen: an agent that never does is restarted with growing waits
#[derive(Debug, Default)]
pub struct AgentMachine {
    /// Failed health checks in a row
    misses: u32,
    /// When the first of them was
    first_miss: Option<Instant>,
    /// Starts since a health check last passed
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
                self.misses = self.misses.saturating_add(1);
                let first = *self.first_miss.get_or_insert(now);
                if self.misses < MISSES_LIMIT || now.saturating_duration_since(first) < 2 * TICK {
                    return AgentAction::None;
                }
                // lost: restarted at once after the first start, later after the next
                let at = *self.next_start.get_or_insert_with(|| match self.tries {
                    0 | 1 => now,
                    n => now + backoff(n - 2),
                });
                if now < at {
                    return AgentAction::None;
                }
                self.tried();
                AgentAction::Restart
            }
            Health::NotRunning => {
                self.misses = 0;
                self.first_miss = None;
                if self.next_start.is_some_and(|at| now < at) {
                    return AgentAction::None;
                }
                self.tried();
                AgentAction::Start
            }
        }
    }

    /// The agent's shell ended at `now` (the agent is gone with it). After a check passed since the last start, it is
    /// started again at once (a connection lost, `wifi off`): not a failure. Before one did, it is a lost agent, as
    /// [`MISSES_LIMIT`] misses are: started again at once the first time, then [`BACKOFF_START`] after the loss,
    /// doubling up to [`BACKOFF_MAX`]. Whether it was lost (a start that didn't bring the agent to work)
    pub fn shell_ended(&mut self, now: Instant) -> (AgentAction, bool) {
        if self.tries == 0 {
            self.tried();
            return (AgentAction::Start, false);
        }
        let at = *self.next_start.get_or_insert_with(|| match self.tries {
            1 => now,
            n => now + backoff(n - 2),
        });
        (self.misses, self.first_miss) = (0, None);
        if now < at {
            return (AgentAction::None, true);
        }
        self.tried();
        (AgentAction::Restart, true)
    }

    /// Failed health checks in a row, since the last that passed or the last start
    pub fn misses(&self) -> u32 {
        self.misses
    }

    /// The agent running is lost ([`MISSES_LIMIT`] failed checks over two rounds) and waits to be started again: it
    /// is let go of until then
    pub fn lost(&self) -> bool {
        self.misses >= MISSES_LIMIT && self.next_start.is_some()
    }

    /// The start brought the agent up: its checks count from here. The waits go on until one passes
    pub fn started(&mut self) {
        (self.misses, self.first_miss, self.next_start) = (0, None, None);
    }

    /// The start failed at `at`: the next waits after it, [`BACKOFF_START`] doubling up to [`BACKOFF_MAX`]
    pub fn start_failed(&mut self, at: Instant) {
        self.next_start = Some(at + backoff(self.tries.saturating_sub(1)));
    }

    /// A start now
    fn tried(&mut self) {
        (self.misses, self.first_miss, self.next_start) = (0, None, None);
        self.tries = self.tries.saturating_add(1);
    }
}

/// The wait after the `n`-th failure in a row (from 0) before the next start: 60, 120, 240, 300, 300… s
fn backoff(n: u32) -> Duration {
    BACKOFF_START.saturating_mul(1 << n.min(3)).min(BACKOFF_MAX)
}

/// Why installing the agent failed. [`agent::ensure_installed`] reads the local APKs only once the device turned out
/// not to hold them: an error that names one of them that isn't there is that read, and says which file and the
/// variables that set it. Any other (`pm path` failing on a device that may well hold the agent) is said as it is
fn install_error(e: &str, server: &Path, test: &Path) -> String {
    match [server, test].into_iter().find(|p| !p.is_file() && e.contains(&p.display().to_string())) {
        Some(path) => {
            let (path, server_var, test_var) = (path.display(), env::U2_SERVER_APK, env::U2_TEST_APK);
            ictl_l10n::trf!(
                "找不到代理 APK：{path}；请设置 {server_var}/{test_var}",
                "Agent APK not found at {path}; set {server_var}/{test_var}"
            )
        }
        None => ictl_l10n::trf!("安装 UiAutomator2 代理失败：{e}", "Installing the UiAutomator2 agent failed: {e}"),
    }
}

/// The agent no longer answers checks ([`MISSES_LIMIT`] in a row): why it is being started again
fn stopped_answering() -> String {
    ictl_l10n::trf!(
        "UiAutomator2 代理连续 {} 次检查都不能用",
        "The UiAutomator2 agent failed {} checks in a row",
        MISSES_LIMIT
    )
}

/// The agent's shell ended before a check passed since it was started: why it is being started again
fn ended_unchecked() -> String {
    ictl_l10n::tr!(
        "UiAutomator2 代理的 shell 在通过检查之前就结束了",
        "The UiAutomator2 agent's shell ended before it passed a check"
    )
    .to_owned()
}

/// The connection the agent was started on: the device, its serial and adb's transport. An agent (and its surface)
/// belongs to that connection alone; where its reads go may move ([`Current::read`])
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

    /// Where adb reaches the device of this connection: its transport when adb gave one, so nothing meant for it
    /// goes to another device on the same serial later
    pub(crate) fn target(&self) -> AdbTarget {
        AdbTarget::new(self.serial.clone(), self.transport_id)
    }
}

/// What a start gives: the surface, in the agent's session, and the shell the agent runs in
pub(crate) struct Started {
    pub(crate) surface: AndroidSurface,
    pub(crate) child: ShellChild,
}

type Boxed<T> = Pin<Box<dyn Future<Output = T> + Send>>;

/// How the agent is started on a device ([`Conn::target`]), with the APKs: [`bring_up`], or a test's stand-in
pub(crate) type Launch =
    Arc<dyn Fn(Adb, AdbTarget, (PathBuf, PathBuf)) -> Boxed<Result<Started, String>> + Send + Sync>;

/// The real start: [`bring_up`]
pub(crate) fn real_launch() -> Launch {
    Arc::new(|adb, target, apks| Box::pin(bring_up(adb, target, apks)))
}

/// Numbers the agents brought up by this process ([`Agent::id`])
static AGENTS: AtomicU64 = AtomicU64::new(0);

/// The agent running on the device controlled
pub(crate) struct Agent {
    conn: Conn,
    /// Which agent this is: another every time one is brought up, on the same connection too
    id: u64,
    surface: Dev,
    /// Where its surface was last told reads go ([`Inner::route_reads`]); `None` before it was
    reads: Option<AdbTarget>,
    /// Reads the agent's shell until it ends (`am instrument` says why in its last lines)
    drain: JoinHandle<()>,
    /// Set when the shell ended: the agent is gone with it
    ended: Arc<AtomicBool>,
}

impl Agent {
    fn new(conn: Conn, surface: Dev, drain: JoinHandle<()>, ended: Arc<AtomicBool>) -> Self {
        Self { conn, id: AGENTS.fetch_add(1, Ordering::Relaxed), surface, reads: None, drain, ended }
    }

    /// The agent brought up on `conn`, in the shell `child`: read until it ends, which is said, marked
    /// ([`Self::ended`]) and wakes the round (`wake`)
    fn in_shell(conn: Conn, surface: Dev, mut child: ShellChild, wake: Arc<Notify>) -> Self {
        let ended = Arc::new(AtomicBool::new(false));
        let drain = tokio::spawn({
            let ended = ended.clone();
            async move {
                let exit = child.wait().await;
                tracing::info!(
                    "{}",
                    ictl_l10n::log_trf!(
                        "代理的 shell 结束了（{exit:?}）：{}",
                        "The agent's shell ended ({exit:?}): {}",
                        child.output_tail()
                    )
                );
                ended.store(true, Ordering::SeqCst);
                // started again now rather than at the next round
                wake.notify_one();
            }
        });
        Self::new(conn, surface, drain, ended)
    }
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
    /// What it gave, and when it ended
    task: JoinHandle<(Result<Started, String>, Instant)>,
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

    /// An agent runs, or is being started, on `conn`: turning Wi-Fi back on there would end it
    pub(crate) fn on(&self, conn: &Conn) -> bool {
        self.running.as_ref().is_some_and(|a| a.conn == *conn)
            || self.starting.as_ref().is_some_and(|s| s.conn == *conn)
    }

    /// The supervisor's health checks of the agent running that failed in a row ([`AgentMachine::misses`])
    pub(crate) fn missed_checks(&self) -> u32 {
        self.machine.misses()
    }

    /// For tests: a health check of the agent running failed, as the supervision round counts it
    #[cfg(test)]
    pub(crate) fn missed_a_check(&mut self) {
        self.machine.on_tick(Instant::now(), Health::Missed);
    }

    /// For tests: `surface` as the agent running on `conn`, ready, in place of a start under way
    #[cfg(test)]
    pub(crate) fn install(&mut self, conn: Conn, surface: Dev) {
        self.starting = None;
        self.running = Some(Agent::new(conn, surface, tokio::spawn(async {}), Arc::default()));
    }

    /// For tests: the shell of the agent running ended, as its drain marks it
    #[cfg(test)]
    pub(crate) fn end_shell(&self) {
        if let Some(a) = &self.running {
            a.ended.store(true, Ordering::SeqCst);
        }
    }

    /// For tests: the wait before the next start is over, as if its time had passed
    #[cfg(test)]
    pub(crate) fn hurry(&mut self) {
        self.machine.next_start = None;
    }

    /// For tests: [`Self::install`], the agent in the shell `child` as a start leaves it
    #[cfg(test)]
    pub(crate) fn install_with_shell(&mut self, conn: Conn, surface: Dev, child: ShellChild, wake: Arc<Notify>) {
        self.starting = None;
        self.running = Some(Agent::in_shell(conn, surface, child, wake));
    }
}

impl Inner {
    /// The screen's geometry as the agent on the device controlled now last read it. `None` without an agent that was
    /// made for the connection the device is reached by now, as [`Self::surface`] has it
    pub(crate) fn display(&self) -> Option<ictl_types::DisplayGeometry> {
        use ictl_android::ops::AndroidOps;
        let conn = Conn::of(self.current.as_ref()?);
        self.agent.running.as_ref().filter(|a| a.conn == conn).map(|a| a.surface.geometry())
    }

    /// Where the control page's picture comes from: the agent on the device controlled now, as [`Self::display`] has
    /// it, over the read route ([`Current::read_target`]). Another agent (started again, on the same connection too),
    /// or the read route moved (a cable plugged in or pulled out), is another route
    pub(crate) fn mjpeg_route(&self) -> Option<MjpegRoute> {
        let current = self.current.as_ref()?;
        let conn = Conn::of(current);
        let agent = self.agent.running.as_ref().filter(|a| a.conn == conn)?;
        Some(MjpegRoute { udid: current.info.udid.clone(), target: current.read_target(), agent: agent.id })
    }

    /// Tells the agent's surface on the device controlled now where reads go ([`Current::read_target`]), when that
    /// isn't what it was told last
    pub(crate) fn route_reads(&mut self) {
        let Some(current) = self.current.as_ref() else { return };
        let (conn, read) = (Conn::of(current), current.read_target());
        let Some(agent) = self.agent.running.as_mut().filter(|a| a.conn == conn) else { return };
        if agent.reads.as_ref() != Some(&read) {
            agent.surface.set_read_target(Some(read.clone()));
            agent.reads = Some(read);
        }
    }

    /// [`Self::surface`] to read through (its `/status`): the agent's surface on the device controlled now, made for
    /// the connection the device is reached by now
    pub(crate) fn agent_surface(&self) -> Option<&Dev> {
        let conn = Conn::of(self.current.as_ref()?);
        self.agent.running.as_ref().filter(|a| a.conn == conn).map(|a| &a.surface)
    }

    /// The surface of the agent on the device controlled now. `None` without one, or when it was made for another
    /// connection than the one the device is reached by now (another device on that serial, the same one connected
    /// again): what it would send could land elsewhere
    pub(crate) fn surface(&mut self) -> Option<&mut Dev> {
        let conn = Conn::of(self.current.as_ref()?);
        self.agent.running.as_mut().filter(|a| a.conn == conn).map(|a| &mut a.surface)
    }

    /// [`Self::surface`] with what the tools remember of its screen, for the loops that take both
    pub(crate) fn surface_and_cache(&mut self) -> Option<(&mut Dev, &mut ictl_behavior::Caches)> {
        let conn = Conn::of(self.current.as_ref()?);
        let dev = self.agent.running.as_mut().filter(|a| a.conn == conn).map(|a| &mut a.surface)?;
        Some((dev, &mut self.cache))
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
        let mut ended = false;
        let health = if let Some(s) = &g.agent.starting {
            if !s.task.is_finished() || self.take_start(g, &conn).await {
                // under way, or up: its first check at the next round
                return;
            }
            Health::NotRunning
        } else {
            match &g.agent.running {
                // its shell ended: gone, started again without waiting for missed checks ([`AgentMachine::shell_ended`])
                Some(a) if a.conn == conn && a.ended.load(Ordering::SeqCst) => {
                    g.agent.running = None;
                    ended = true;
                    Health::NotRunning
                }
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
            }
        };
        // Wi-Fi is being turned back on for this device: adbd restarts, the agent is started where it is after that
        let reenabling = g.keeper.reenabling_for(&conn.id);
        if health == Health::NotRunning && reenabling {
            return;
        }
        let action = if ended {
            let (action, lost) = g.agent.machine.shell_ended(Instant::now());
            if lost {
                let why = ended_unchecked();
                tracing::warn!("{}", ictl_l10n::log_trf!("{}，重新启动", "{}, starting it again", why));
                g.agent_failed(&why, &[]);
                g.state = DeviceState::WdaStarting { last_error: Some(why) };
            }
            action
        } else {
            g.agent.machine.on_tick(Instant::now(), health)
        };
        if !ended && (action == AgentAction::Restart || g.agent.machine.lost()) {
            tracing::warn!("{}", ictl_l10n::log_trf!("{}，重新启动", "{}, starting it again", stopped_answering()));
            // gone with it: nothing is sent to an agent that doesn't answer
            g.agent.running = None;
            g.agent_failed(&stopped_answering(), &[]);
            g.state = DeviceState::WdaStarting { last_error: Some(stopped_answering()) };
        }
        match action {
            AgentAction::None => {}
            AgentAction::Start | AgentAction::Restart if !reenabling => self.spawn_start(g, conn),
            AgentAction::Start | AgentAction::Restart => {}
        }
        match health {
            Health::Ready => {
                g.state = DeviceState::Ready;
                if let Some(e) = g.alerts.agent.ready() {
                    g.alerts.push(e);
                }
            }
            Health::Missed => tracing::debug!("the agent's health check failed"),
            Health::NotRunning => {}
        }
    }

    /// Takes the result of the start that finished. True when it brought the agent up, made for `conn`, with the
    /// device controlled on it; else its error is the state's and the next start waits
    async fn take_start(&self, g: &mut Inner, conn: &Conn) -> bool {
        let Some(mut s) = g.agent.starting.take() else { return false };
        let (outcome, ended) = (&mut s.task)
            .await
            .unwrap_or_else(|e| (Err(ictl_l10n::trf!("启动任务异常：{e}", "Start task failed: {e}")), Instant::now()));
        if s.conn != *conn {
            tracing::debug!("dropped the agent started on {}: the device is reached another way now", s.conn.serial);
            return false;
        }
        // the other device's id, when another one is on the serial: an alert names neither
        let mut others = Vec::new();
        let started = outcome.and_then(|started| {
            // the device on the serial when the surface was opened: the one controlled, or nothing is sent to it
            match identity::device_id(started.surface.device_props(), &conn.serial) {
                Ok(id) if id == conn.id => Ok(started),
                Ok(id) => {
                    others.push(id.to_string());
                    Err(ictl_l10n::trf!(
                        "{} 上现在是另一台设备（{id}）",
                        "{} is another device now ({id})",
                        conn.serial
                    ))
                }
                Err(e) => Err(e),
            }
        });
        match started {
            Ok(Started { surface, child }) => {
                tracing::info!("{}", ictl_l10n::log_tr!("UiAutomator2 代理已就绪", "The UiAutomator2 agent is ready"));
                g.agent.running = Some(Agent::in_shell(conn.clone(), Dev::Agent(surface), child, self.wake.clone()));
                g.route_reads();
                g.agent.machine.started();
                g.state = DeviceState::Ready;
                true
            }
            Err(e) => {
                tracing::warn!(
                    "{}",
                    ictl_l10n::log_trf!(
                        "UiAutomator2 代理启动失败：{e}",
                        "The UiAutomator2 agent failed to start: {e}"
                    )
                );
                g.agent.machine.start_failed(ended);
                g.agent_failed(&e, &others);
                g.state = DeviceState::WdaStarting { last_error: Some(e) };
                false
            }
        }
    }

    /// Starts the agent on `conn` in a task of its own; a later round takes its result ([`Self::take_start`]). The
    /// round is woken when it is done. The error of the start before stays to be seen until this one ends
    fn spawn_start(&self, g: &mut Inner, conn: Conn) {
        // an update takes the maintenance lease: nothing is started under it
        let maintenance = match self.cfg.maintenance_shared() {
            Ok(lease) => lease,
            Err(e) => {
                tracing::warn!(
                    "{}",
                    ictl_l10n::log_trf!(
                        "获取维护共享锁失败，没有启动 UiAutomator2 代理：{e}",
                        "Failed to acquire shared maintenance lock, the UiAutomator2 agent wasn't started: {e}"
                    )
                );
                g.agent.machine.start_failed(Instant::now());
                g.state = DeviceState::WdaStarting { last_error: Some(e.to_string()) };
                return;
            }
        };
        if !matches!(g.state, DeviceState::WdaStarting { last_error: Some(_) }) {
            g.state = DeviceState::WdaStarting { last_error: None };
        }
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
        let launch = (self.launch)(self.cfg.adb.clone(), conn.target(), self.cfg.agent_apks.clone());
        let wake = self.wake.clone();
        let task = tokio::spawn(async move {
            let _maintenance = maintenance;
            let r = launch.await;
            let ended = Instant::now();
            wake.notify_one();
            (r, ended)
        });
        g.agent.starting = Some(Starting { conn, task });
    }
}

/// Installs the agent when the device doesn't hold these APKs (their hashes, [`agent::ensure_installed`]), starts it,
/// waits until it answers and opens the surface, which opens the agent's session: a session before the first health
/// check, without which a healthy agent is taken for dead
async fn bring_up(adb: Adb, target: AdbTarget, (server, test): (PathBuf, PathBuf)) -> Result<Started, String> {
    match agent::ensure_installed(&adb, &target, &server, &test).await {
        Ok(true) => tracing::info!(
            "{}",
            ictl_l10n::log_trf!(
                "已安装 UiAutomator2 代理 {}",
                "Installed the UiAutomator2 agent {}",
                agent::AGENT_VERSION
            )
        ),
        Ok(false) => {}
        Err(e) => return Err(install_error(&e, &server, &test)),
    }
    let mut child = agent::start(&adb, &target).await.map_err(|e| {
        ictl_l10n::trf!("启动 UiAutomator2 代理失败：{e}", "Starting the UiAutomator2 agent failed: {e}")
    })?;
    let client = U2Client::new(adb.clone(), target.clone());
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
    let surface = AndroidSurface::connect(adb, target).await?;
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
        m.started();
        for i in 1..=100 {
            assert_eq!(m.on_tick(t + TICK * i, Health::Ready), AgentAction::None, "tick {i}");
        }
    }

    #[test]
    fn three_misses_restart() {
        let t = Instant::now();
        let mut m = AgentMachine::default();
        m.on_tick(t, Health::NotRunning);
        m.started();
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

    /// Each start fails 5 s after it began: the next is 60, 120, 240, 300, 300 s after that failure
    #[test]
    fn start_failures_back_off() {
        let t = Instant::now();
        let mut m = AgentMachine::default();
        let (mut failures, mut waits): (Vec<Instant>, Vec<u64>) = (Vec::new(), Vec::new());
        for i in 0..2000u32 {
            let now = t + S * i;
            if m.on_tick(now, Health::NotRunning) == AgentAction::Start {
                if let Some(failed) = failures.last() {
                    waits.push((now - *failed).as_secs());
                }
                failures.push(now + 5 * S);
                m.start_failed(now + 5 * S);
            }
        }
        assert_eq!(waits[..5], [60, 120, 240, 300, 300]);
        assert!(waits[5..].iter().all(|&w| w == 300), "{waits:?}");
    }

    /// A start that took longer than the wait (an install, then the whole ready wait) still waits after its failure,
    /// so the failure stays to be seen
    #[test]
    fn a_long_failed_start_waits_from_its_failure() {
        let t = Instant::now();
        let mut m = AgentMachine::default();
        assert_eq!(m.on_tick(t, Health::NotRunning), AgentAction::Start);
        m.start_failed(t + 70 * S);
        assert_eq!(m.on_tick(t + 80 * S, Health::NotRunning), AgentAction::None);
        assert_eq!(m.on_tick(t + 129 * S, Health::NotRunning), AgentAction::None);
        assert_eq!(m.on_tick(t + 130 * S, Health::NotRunning), AgentAction::Start);
    }

    /// An agent that comes up but never passes a check (a zombie, a tree slower than 5 s) is restarted with growing
    /// waits, not in a loop: a start that succeeds isn't an agent that works
    #[test]
    fn a_zombie_agent_is_restarted_with_backoff() {
        let t = Instant::now();
        let mut m = AgentMachine::default();
        assert_eq!(m.on_tick(t, Health::NotRunning), AgentAction::Start);
        let mut at = t;
        let mut restarts = Vec::new();
        m.started();
        while restarts.len() < 3 {
            at += TICK;
            assert!(at < t + 3600 * S, "{restarts:?}");
            if m.on_tick(at, Health::Missed) == AgentAction::Restart {
                restarts.push(at);
                m.started();
            }
        }
        // the first as soon as three misses over two rounds make the loss plain, the next 60 s and 120 s after it
        assert_eq!(restarts[0] - t, 3 * TICK);
        assert_eq!(restarts[1] - restarts[0], 3 * TICK + 60 * S);
        assert_eq!(restarts[2] - restarts[1], 3 * TICK + 120 * S);
        // a check that passes starts the waits over
        at += TICK;
        assert_eq!(m.on_tick(at, Health::Ready), AgentAction::None);
        for _ in 0..2 {
            at += TICK;
            assert_eq!(m.on_tick(at, Health::Missed), AgentAction::None);
        }
        at += TICK;
        assert_eq!(m.on_tick(at, Health::Missed), AgentAction::Restart);
    }

    /// A loss that must wait is let go of at once (nothing is sent to it), and the start waits as a failed one does
    #[test]
    fn a_lost_agent_waits_without_being_used() {
        let t = Instant::now();
        let mut m = AgentMachine::default();
        m.on_tick(t, Health::NotRunning);
        m.started();
        let restart = (1..=3).map(|i| m.on_tick(t + TICK * i, Health::Missed)).last();
        assert_eq!(restart, Some(AgentAction::Restart));
        assert!(!m.lost(), "restarted, not waiting");
        m.started();
        let lost_at = t + TICK * 6;
        for i in 4..=6 {
            assert_eq!(m.on_tick(t + TICK * i, Health::Missed), AgentAction::None);
        }
        assert!(m.lost());
        // let go of: not running from here
        assert_eq!(m.on_tick(lost_at + TICK, Health::NotRunning), AgentAction::None);
        assert!(!m.lost());
        assert_eq!(m.on_tick(lost_at + 59 * S, Health::NotRunning), AgentAction::None);
        assert_eq!(m.on_tick(lost_at + 60 * S, Health::NotRunning), AgentAction::Start);
    }

    /// Rounds woken early (adb's device list, a start ending) can come seconds apart: misses count only once they
    /// span two rounds' time
    #[test]
    fn misses_must_span_two_ticks() {
        let t = Instant::now();
        let mut m = AgentMachine::default();
        m.on_tick(t, Health::NotRunning);
        m.started();
        assert_eq!(m.on_tick(t + S, Health::Ready), AgentAction::None);
        let first = t + 2 * S;
        for i in 0..5 {
            assert_eq!(m.on_tick(first + S * i, Health::Missed), AgentAction::None, "miss {i}");
        }
        assert_eq!(m.on_tick(first + 2 * TICK - S, Health::Missed), AgentAction::None);
        assert_eq!(m.on_tick(first + 2 * TICK, Health::Missed), AgentAction::Restart);
    }

    /// The shell of an agent that passed a check ends (a connection lost, `wifi off`): started again at once, not a
    /// failure, as often as that happens
    #[test]
    fn a_shell_ending_after_a_passed_check_restarts_at_once() {
        let t = Instant::now();
        let mut m = AgentMachine::default();
        assert_eq!(m.on_tick(t, Health::NotRunning), AgentAction::Start);
        m.started();
        for i in 1..=5 {
            assert_eq!(m.on_tick(t + TICK * (2 * i), Health::Ready), AgentAction::None);
            assert_eq!(m.shell_ended(t + TICK * (2 * i) + S), (AgentAction::Start, false), "end {i}");
            m.started();
        }
    }

    /// A start that comes up and whose shell ends before any check passes, again and again: started again at once the
    /// first time, then 60, 120, 240 s after each end, each one lost (counted toward the agent-down alert)
    #[test]
    fn a_shell_ending_before_any_check_backs_off() {
        let t = Instant::now();
        let mut m = AgentMachine::default();
        assert_eq!(m.on_tick(t, Health::NotRunning), AgentAction::Start);
        m.started();
        assert_eq!(m.shell_ended(t + S), (AgentAction::Restart, true), "the first: at once");
        let mut ended = t + S;
        let mut waits = Vec::new();
        for _ in 0..3 {
            m.started();
            // up a second after its start, its shell ends a second later
            ended += 2 * S;
            assert_eq!(m.shell_ended(ended), (AgentAction::None, true));
            let mut at = ended;
            loop {
                at += S;
                assert!(at < t + 3600 * S, "{waits:?}");
                if m.on_tick(at, Health::NotRunning) == AgentAction::Start {
                    break;
                }
            }
            waits.push((at - ended).as_secs());
            ended = at;
        }
        assert_eq!(waits, [60, 120, 240]);
        // a check that passes starts the waits over
        m.started();
        assert_eq!(m.on_tick(ended + TICK, Health::Ready), AgentAction::None);
        assert_eq!(m.shell_ended(ended + TICK + S), (AgentAction::Start, false));
    }

    #[test]
    fn only_a_local_file_error_is_a_missing_apk() {
        let tmp = tempfile::tempdir().unwrap();
        let (server, test) = (tmp.path().join("server.apk"), tmp.path().join("test.apk"));
        let en = |e: &str| ictl_l10n::with_lang(ictl_l10n::Lang::En, || install_error(e, &server, &test));
        // `pm path` failed on a device that may hold the agent: no word of the APKs, though neither is here
        assert_eq!(en("device offline"), "Installing the UiAutomator2 agent failed: device offline");
        // the local file couldn't be read
        let read = format!("Cannot read {}: No such file or directory (os error 2)", server.display());
        assert!(en(&read).starts_with(&format!("Agent APK not found at {}", server.display())), "{}", en(&read));
    }

    #[test]
    fn missing_apk_reports_path() {
        let tmp = tempfile::tempdir().unwrap();
        let (server, test) = (tmp.path().join("server.apk"), tmp.path().join("test.apk"));
        std::fs::write(&server, b"apk").unwrap();
        let read = format!("Cannot read {}: No such file or directory (os error 2)", test.display());
        let en = ictl_l10n::with_lang(ictl_l10n::Lang::En, || install_error(&read, &server, &test));
        assert_eq!(
            en,
            format!("Agent APK not found at {}; set {}/{}", test.display(), env::U2_SERVER_APK, env::U2_TEST_APK)
        );
        let zh = ictl_l10n::with_lang(ictl_l10n::Lang::Zh, || install_error(&read, &server, &test));
        assert!(zh.contains(&test.display().to_string()) && zh.contains(env::U2_TEST_APK), "{zh}");
    }
}
