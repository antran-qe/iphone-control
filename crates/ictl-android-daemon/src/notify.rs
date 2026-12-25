//! The Android daemon's alerts (Telegram, Bark, Slack: sent by `ictl-notify`), in the iOS daemon's voice
//! (`ictl-daemon/src/notify.rs`). What finds an event pushes it to `Inner::alerts` while it holds the device; the
//! holder then flushes them (`Daemon::flush_alerts`): each let through by its dedup, logged, and sent in the
//! background, never while the device lock is held. An alert names the device as the daemon knows it (its model, or
//! an emulator's AVD name), never by its serial.

use std::future::Future;
use std::sync::{Mutex, PoisonError, Weak};
use std::time::{Duration, Instant};

use ictl_android::identity::DeviceId;
use ictl_protocol::DeviceState;
use tokio::task::{JoinError, JoinSet};

use crate::core::{Current, Daemon, Inner};

mod watch;
pub(crate) use watch::{AgentWatch, OfflineWatch, Seen};

/// What Bark collects the Android daemon's alerts under
const GROUP: &str = "Android";
/// What an alert calls the device when the daemon knows nothing of it
const ANY_DEVICE: &str = "Android";
/// How long shutdown waits for the alerts still being sent, as the iOS daemon's `NOTIFY_DRAIN`
pub(crate) const NOTIFY_DRAIN: Duration = Duration::from_secs(2);
/// The longest a task's title or the action it asks for is told, in characters
const TASK_WORDS: usize = 80;
/// The longest the agent's last error is told, in characters
const WHY_WORDS: usize = 200;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Event {
    /// The device under test (the one controlled last) can't be used for `minutes`. `name`: that device's name,
    /// `None` when no device was found since the daemon started; `now_using`: the device the daemon controls instead;
    /// `wifi`: Wi-Fi control was turned on for it, so how to get it back over Wi-Fi is said too (Wi-Fi spec 7)
    DeviceOffline { minutes: u64, name: Option<String>, now_using: Option<String>, wifi: bool },
    /// Devices are found (adb lists them, usable or not) and none has been controlled since the daemon started, for
    /// `minutes`; `state`: the daemon's state for people when it says why (never a serial). Told under
    /// [`Event::DeviceOffline`]'s key, in its place: no sample of its own
    Uncontrolled { minutes: u64, state: Option<String> },
    /// That device is back, after `minutes` away; `still_using`: the other device the daemon keeps controlling
    DeviceOnline { minutes: u64, name: String, still_using: Option<String> },
    /// The saved PIN didn't unlock the phone (or it can't be told whether it was submitted, the record kept):
    /// auto-unlock is off for the device until `unlock-reset`
    UnlockDisabled,
    /// No device can be used and one waits for its USB debugging to be allowed
    NeedsTrust,
    /// The agent wouldn't get ready, start after start; `why`: its last error, its serials told as the device's name
    /// ([`Inner::agent_failed`])
    AgentDown { why: String },
    /// The agent is ready again after [`Event::AgentDown`]
    AgentBack,
    /// The daemon before this one ended without shutting down cleanly. `recent`: the abnormal restarts in the last
    /// hour (this one too); `suppressed`: the ones within the cooldown since the last alert
    DaemonRestarted { recent: u32, suppressed: u32 },
    /// A question of an AI task nobody answered ([`ictl_tasks::Tasks::unanswered`]). Only its title and what it
    /// asks to do, not the details: they may quote what is about to be sent, which no third-party service gets
    TaskWaiting { title: String, action: String },
}

impl Event {
    /// What the dedup knows the event by: one of a key is told once until cleared or its cooldown passed
    pub(crate) fn key(&self) -> &'static str {
        match self {
            Self::DeviceOffline { .. } | Self::Uncontrolled { .. } => "offline",
            Self::DeviceOnline { .. } => "online",
            Self::UnlockDisabled => "unlock",
            Self::NeedsTrust => "trust",
            Self::AgentDown { .. } => "agent",
            Self::AgentBack => "agent-back",
            Self::DaemonRestarted { .. } => "daemon",
            Self::TaskWaiting { .. } => "task-waiting",
        }
    }

    /// How often it may be told ([`ictl_notify::Dedup::should_send`]): a lack of trust once until it is cleared, the
    /// restarts at most every [`ALERT_COOLDOWN`](ictl_notify::run_state::ALERT_COOLDOWN), the rest every time (what
    /// finds them tells each once: a device is disabled once until `unlock-reset`, a question once)
    pub(crate) fn cooldown(&self) -> Option<Duration> {
        match self {
            Self::NeedsTrust => None,
            Self::DaemonRestarted { .. } => Some(ictl_notify::run_state::ALERT_COOLDOWN),
            Self::DeviceOffline { .. }
            | Self::Uncontrolled { .. }
            | Self::DeviceOnline { .. }
            | Self::UnlockDisabled
            | Self::AgentDown { .. }
            | Self::AgentBack
            | Self::TaskWaiting { .. } => Some(Duration::ZERO),
        }
    }

    /// One of each event (`iphone-control notify-test`), in the enum's order; the device is Android
    pub(crate) fn samples() -> Vec<Event> {
        Self::samples_naming(ANY_DEVICE)
    }

    /// [`Self::samples`], the device that went away and came back called `device`
    fn samples_naming(device: &str) -> Vec<Event> {
        vec![
            Self::DeviceOffline { minutes: 10, name: Some(device.to_owned()), now_using: None, wifi: false },
            Self::DeviceOnline { minutes: 12, name: device.to_owned(), still_using: None },
            Self::UnlockDisabled,
            Self::NeedsTrust,
            Self::AgentDown {
                why: ictl_l10n::tr!("（测试）代理没有响应", "(test) the agent didn't answer").into()
            },
            Self::AgentBack,
            Self::DaemonRestarted { recent: 1, suppressed: 0 },
            Self::TaskWaiting {
                title: ictl_l10n::tr!("（测试）给妈妈发消息", "(test) Message Mom").into(),
                action: ictl_l10n::tr!("发送消息", "Send a message").into(),
            },
        ]
    }

    /// The sample's short name: `notify-test <name>` sends that one alone
    pub(crate) fn sample_name(&self) -> &'static str {
        self.key()
    }

    /// The title and the body, in the language of the time. `device`: the device controlled, as the daemon knows it
    /// (the one that went away and came back is named by the event itself)
    pub(crate) fn title_body(&self, device: &str) -> (String, String) {
        match self {
            Self::DeviceOffline { minutes, name: Some(name), now_using, wifi } => (
                {
                    let m = ictl_notify::minutes(*minutes);
                    ictl_l10n::trf!("{name} 已离线 {m}", "{name} offline for {m}")
                },
                {
                    let body = match now_using {
                        Some(other) => ictl_l10n::trf!(
                            "连不上这台手机：检查 USB 线或无线调试，以及手机是否没电关机。agent 现在控制的是另一台设备：{other}。",
                            "Can't reach this phone: check the USB cable or wireless debugging, and whether it ran out of battery. The agent now controls another device: {other}."
                        ),
                        None => ictl_l10n::tr!(
                            "连不上这台手机：检查 USB 线或无线调试，以及手机是否没电关机。守护进程在等它回来，重新连上后会自动恢复。",
                            "Can't reach this phone: check the USB cable or wireless debugging, and whether it ran out of battery. The daemon waits for it to come back and recovers automatically once it is reconnected."
                        )
                        .into(),
                    };
                    if *wifi {
                        let plug_in = ictl_l10n::tr!(
                            "如果手机重启过或换了网络，它的 Wi-Fi 连接（adb tcpip）就没了：用 USB 接一次，守护进程会重新打开 Wi-Fi。",
                            "If the phone restarted or changed networks, its Wi-Fi connection (adb tcpip) is gone: plug it in by USB once and the daemon turns Wi-Fi back on."
                        );
                        format!("{body}\n{plug_in}")
                    } else {
                        body
                    }
                },
            ),
            Self::DeviceOffline { minutes, name: None, .. } => (
                {
                    let m = ictl_notify::minutes(*minutes);
                    ictl_l10n::trf!("{m}没有安卓设备", "No Android device for {m}")
                },
                ictl_l10n::tr!(
                    "守护进程启动以来没有找到安卓设备：检查 USB 线、手机是否打开了 USB 调试，再用 iphone-control devices 看看。",
                    "No Android device has been found since the daemon started: check the USB cable and that USB debugging is on, then see iphone-control devices."
                )
                .into(),
            ),
            Self::Uncontrolled { minutes, state } => {
                let state = state
                    .as_deref()
                    .map(|s| {
                        let s = short(s, WHY_WORDS);
                        ictl_l10n::trf!("\n状态：{s}", "\nState: {s}")
                    })
                    .unwrap_or_default();
                (
                    {
                        let m = ictl_notify::minutes(*minutes);
                        ictl_l10n::trf!("{m}没有控制安卓设备", "No Android device controlled for {m}")
                    },
                    ictl_l10n::trf!(
                        "找到了安卓设备，但守护进程启动以来没有控制其中任何一台。{state}\n用 iphone-control status 看原因，用 iphone-control select 选一台。",
                        "Android devices were found, but the daemon hasn't controlled any of them since it started.{state}\nSee why with iphone-control status; choose one with iphone-control select."
                    ),
                )
            }
            Self::DeviceOnline { minutes, name, still_using } => {
                let m = ictl_notify::minutes(*minutes);
                (
                    ictl_l10n::trf!("{name} 已重新连上", "{name} reconnected"),
                    match still_using {
                        Some(other) => ictl_l10n::trf!(
                            "离线约 {m}。守护进程继续控制 {other}，不会自动切回；要换回这台，运行 iphone-control select。",
                            "Offline for about {m}. The daemon keeps controlling {other} and doesn't switch back by itself; to switch back, run iphone-control select."
                        ),
                        None => ictl_l10n::trf!(
                            "离线约 {m}，正在自动恢复。",
                            "Offline for about {m}, recovering automatically."
                        ),
                    },
                )
            }
            Self::UnlockDisabled => (
                ictl_l10n::trf!("{device} 自动解锁失败，已停用", "{device}: auto-unlock failed and was disabled"),
                ictl_l10n::tr!(
                    "保存的 PIN 输完手机仍锁着（可能 PIN 不对），或输入途中出错、无法确认是否已提交。为免累计输错，这台手机的自动解锁已停用。\n请手动解锁手机，用 iphone-control passcode set 核对 PIN，再运行 iphone-control unlock-reset。",
                    "The phone stayed locked after the saved PIN was entered (it may be wrong), or something went wrong while entering it so it's unclear whether it was submitted. Auto-unlock is now off for this phone so wrong attempts don't pile up.\nUnlock the phone by hand, check the PIN with iphone-control passcode set, then run iphone-control unlock-reset."
                )
                .into(),
            ),
            Self::NeedsTrust => (
                ictl_l10n::trf!("{device} 等待允许 USB 调试", "{device} is waiting for USB debugging to be allowed"),
                ictl_l10n::tr!(
                    "手机在问「允许 USB 调试吗？」：请在手机上点「允许」（可勾选「一律允许使用这台计算机进行调试」）。为免授权过期后再问，建议在开发者选项里打开「停用 adb 授权超时功能」。",
                    "The phone asks “Allow USB debugging?”: tap Allow on the phone (you can tick “Always allow from this computer”). So it doesn't ask again once the authorization expires, turn on “Disable adb authorization timeout” in Developer options."
                )
                .into(),
            ),
            Self::AgentDown { why } => {
                let why = short(why, WHY_WORDS);
                (
                    ictl_l10n::trf!("{device} 的 UiAutomator2 代理起不来", "{device}: the UiAutomator2 agent won't start"),
                    ictl_l10n::trf!(
                        "代理一次次启动都没能就绪，最后一次的错误：{why}\n守护进程会继续重试。排查：iphone-control doctor",
                        "The agent didn't get ready, start after start. The last error: {why}\nThe daemon keeps trying. Troubleshoot: iphone-control doctor"
                    ),
                )
            }
            Self::AgentBack => (
                ictl_l10n::trf!("{device} 的 UiAutomator2 代理已恢复", "{device}: the UiAutomator2 agent is back"),
                ictl_l10n::tr!("代理重新就绪，可以正常操作了。", "The agent is ready again and everything works.").into(),
            ),
            Self::DaemonRestarted { recent, suppressed } => {
                let extra = if *suppressed > 0 && *recent > *suppressed {
                    ictl_l10n::trf!(
                        "\n冷却期内已合并 {suppressed} 次异常重启（近 1 小时共 {recent} 次）；如持续发生请排查循环崩溃。",
                        "\n{suppressed} earlier abnormal restart(s) were suppressed during cooldown ({recent} in the last hour); check for a crash loop if this keeps happening."
                    )
                } else if *suppressed > 0 {
                    ictl_l10n::trf!(
                        "\n自上次通知起冷却期内已合并 {suppressed} 次异常重启；如持续发生请排查循环崩溃。",
                        "\n{suppressed} earlier abnormal restart(s) were suppressed since the previous alert; check for a crash loop if this keeps happening."
                    )
                } else if *recent > 1 {
                    ictl_l10n::trf!("\n近 1 小时内已异常重启 {recent} 次。", "\n{recent} abnormal restarts in the last hour.")
                } else {
                    String::new()
                };
                (
                    ictl_l10n::trf!(
                        "{device}：守护进程异常退出后已重启",
                        "{device}: daemon restarted after an unexpected exit"
                    ),
                    ictl_l10n::trf!(
                        "上一个安卓守护进程未正常关闭就退出了（可能是崩溃、被系统终止或主机断电），现已重新启动。{extra}\n排查：iphone-control status（或查看 logs/daemon.log）",
                        "The previous Android daemon exited without shutting down cleanly (crash, killed by the OS, or power loss) and has been restarted.{extra}\nCheck: iphone-control status (or logs/daemon.log)"
                    ),
                )
            }
            Self::TaskWaiting { title, action } => {
                let title = short(title, TASK_WORDS);
                let action = short(action, TASK_WORDS);
                (
                    ictl_l10n::trf!("{device}：AI 任务在等你确认", "{device}: an AI task is waiting for you"),
                    ictl_l10n::trf!(
                        "任务「{title}」要做：{action}\n打开控制台同意或拒绝；不答复的话任务会一直等着。",
                        "Task “{title}” wants to: {action}\nOpen the viewer to approve or reject it; the task waits until you answer."
                    ),
                )
            }
        }
    }
}

/// Every alert's sample (`iphone-control notify-test`), the device called Android: (name, title, body), in the
/// language of the time
pub fn sample_events() -> Vec<(&'static str, String, String)> {
    sample_words(Event::samples(), ANY_DEVICE)
}

/// [`sample_events`], the device called `device`
pub fn sample_events_for(device: &str) -> Vec<(&'static str, String, String)> {
    sample_words(Event::samples_naming(device), device)
}

/// The words of `samples` about `device`, with each one's name
fn sample_words(samples: Vec<Event>, device: &str) -> Vec<(&'static str, String, String)> {
    samples
        .iter()
        .map(|e| {
            let (title, body) = e.title_body(device);
            (e.sample_name(), title, body)
        })
        .collect()
}

/// `s` on one line, cut to `max` characters
fn short(s: &str, max: usize) -> String {
    let line = s.split_whitespace().collect::<Vec<_>>().join(" ");
    match line.char_indices().nth(max) {
        Some((i, _)) => format!("{}…", &line[..i]),
        None => line,
    }
}

/// `s` with each of `known` (what to find, what to say in its place) and every adb serial of an emulator
/// (`emulator-<port>`) told as `device`: what an alert says of an error carries no serial. The longest found first, so
/// a serial inside another (a wireless debugging service's name) goes with it
fn unserial(s: &str, known: &[(&str, &str)], device: &str) -> String {
    let mut known: Vec<&(&str, &str)> = known.iter().filter(|(find, _)| !find.is_empty()).collect();
    known.sort_by_key(|(find, _)| std::cmp::Reverse(find.len()));
    let mut out = s.to_owned();
    for (find, told) in known {
        out = out.replace(find, told);
    }
    const EMULATOR: &str = "emulator-";
    let mut told = String::with_capacity(out.len());
    let mut rest = out.as_str();
    while let Some(at) = rest.find(EMULATOR) {
        let after = &rest[at + EMULATOR.len()..];
        let port = after.bytes().take_while(u8::is_ascii_digit).count();
        if port == 0 {
            told.push_str(&rest[..at + EMULATOR.len()]);
        } else {
            told.push_str(&rest[..at]);
            told.push_str(device);
        }
        rest = &after[port..];
    }
    told.push_str(rest);
    told
}

impl Inner {
    /// A start of the agent on the device controlled that didn't bring it to work, `why` its error, counted
    /// ([`AgentWatch::failed`]). The alert it may make carries no serial ([`unserial`]): the device's serial and id are
    /// told as its name (the device when it has none), and so are `others` (the id of another device found on its
    /// serial), as another device. `why` stays as it is for the log and the state
    pub(crate) fn agent_failed(&mut self, why: &str, others: &[String]) {
        let unnamed = ictl_l10n::tr!("设备", "the device");
        let another = ictl_l10n::tr!("另一台设备", "another device");
        let (serial, id, name) = match &self.current {
            Some(c) => {
                let name = c.info.name.trim();
                (c.serial.clone(), c.id.to_string(), if name.is_empty() { unnamed } else { name }.to_owned())
            }
            None => (String::new(), String::new(), unnamed.to_owned()),
        };
        let mut known = vec![(serial.as_str(), name.as_str()), (id.as_str(), name.as_str())];
        known.extend(others.iter().map(|o| (o.as_str(), another)));
        if let Some(e) = self.alerts.agent.failed(&unserial(why, &known, &name)) {
            self.alerts.push(e);
        }
    }
}

/// The alerts found and not yet told, what was told, and what watches for them ([`Inner::alerts`])
#[derive(Debug)]
pub(crate) struct Alerts {
    outbox: Vec<Event>,
    pub(crate) dedup: ictl_notify::Dedup,
    /// The device under test ([`Daemon::watch`])
    pub(crate) offline: OfflineWatch,
    /// The agent's starts that failed on the device controlled ([`crate::supervise`])
    pub(crate) agent: AgentWatch,
    /// The device [`Self::agent`] counts for: another one forgets what it counted ([`Self::controlling`])
    agent_device: Option<DeviceId>,
}

impl Alerts {
    /// Nothing found yet; no device controlled from `started`
    pub(crate) fn new(started: Instant) -> Self {
        Self {
            outbox: Vec::new(),
            dedup: ictl_notify::Dedup::default(),
            offline: OfflineWatch::new(started),
            agent: AgentWatch::default(),
            agent_device: None,
        }
    }

    /// `id` is controlled from now: the agent's failures counted on another device are forgotten, the ones of this
    /// device kept, across a time away too (connected again)
    pub(crate) fn controlling(&mut self, id: &DeviceId) {
        if self.agent_device.as_ref() != Some(id) {
            self.agent.forget();
            self.agent_device = Some(id.clone());
        }
    }

    /// `e` told at the next flush ([`Daemon::flush_alerts`])
    pub(crate) fn push(&mut self, e: Event) {
        self.outbox.push(e);
    }

    /// The alerts not yet told, in the order found; none left
    pub(crate) fn take(&mut self) -> Vec<Event> {
        std::mem::take(&mut self.outbox)
    }
}

/// The alerts being sent, in the background ([`Daemon::sends`]): the daemon never waits for one at work; shutdown
/// gives them [`NOTIFY_DRAIN`] ([`Self::drain`])
#[derive(Default)]
pub(crate) struct Sends(Mutex<SendSet>);

#[derive(Default)]
struct SendSet {
    tasks: JoinSet<()>,
    /// The drain began: no more sends
    closed: bool,
}

impl Sends {
    /// Sends `fut` in the background, the ones done reaped first. Dropped once the drain began
    pub(crate) fn spawn(&self, fut: impl Future<Output = ()> + Send + 'static) {
        let mut set = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        while let Some(done) = set.tasks.try_join_next() {
            log_join_error(done);
        }
        if !set.closed {
            set.tasks.spawn(fut);
        }
    }

    /// The sends not reaped yet
    #[cfg(test)]
    pub(crate) fn pending(&self) -> usize {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).tasks.len()
    }

    /// Waits up to `within` for the sends under way, then aborts the rest; none starts after
    pub(crate) async fn drain(&self, within: Duration) {
        let mut tasks = {
            let mut set = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            set.closed = true;
            std::mem::take(&mut set.tasks)
        };
        let _ = tokio::time::timeout(within, async {
            while let Some(done) = tasks.join_next().await {
                log_join_error(done);
            }
        })
        .await;
        tasks.shutdown().await;
    }
}

fn log_join_error(res: Result<(), JoinError>) {
    if let Err(e) = res
        && e.is_panic()
    {
        tracing::warn!("sending a notification panicked: {e}");
    }
}

impl Daemon {
    /// After a round, what it found of the device under test ([`OfflineWatch`]), and a device waiting for its USB
    /// debugging to be allowed while none can be used: told once, until the state is another
    pub(crate) fn watch(&self, g: &mut Inner) {
        let chosen = self.cfg.device.as_deref().or(g.saved.selected.as_deref()).and_then(|d| DeviceId::parse(d.trim()));
        let seen = self.seen(g);
        let current = g.current.as_ref().map(|c| (&c.id, called(c)));
        let present = |id: &DeviceId| g.found.device(id).is_some();
        let on_wifi = |id: &DeviceId| self.wifi.get(id).is_some();
        let offline = g.alerts.offline.observe(
            Instant::now(),
            self.cfg.offline_alert,
            current,
            chosen.as_ref(),
            &present,
            &on_wifi,
            &seen,
        );
        if let Some(e) = offline {
            g.alerts.push(e);
        }
        if g.state == DeviceState::NeedsTrust {
            g.alerts.push(Event::NeedsTrust);
        } else {
            g.alerts.dedup.clear(Event::NeedsTrust.key());
        }
    }

    /// What the round found, for the watch while no device has been controlled ([`Seen`]): nothing adb lists; a device
    /// waiting for its USB debugging to be allowed (its own alert), or the default instance beside named ones with no
    /// device selected for it (by design), told nothing; else devices none of which is controlled, with the state when
    /// it says why. That state is one that names no serial: another instance's, or a selection to make
    fn seen(&self, g: &Inner) -> Seen {
        if g.found.devices.is_empty() && g.found.unusable.is_empty() {
            return Seen::Nothing;
        }
        let selected = self.cfg.device.is_some() || g.saved.selected.is_some();
        match &g.state {
            DeviceState::NeedsTrust => Seen::Quiet,
            // with nothing selected, only the default instance beside named ones needs a selection
            DeviceState::NeedsSelection if !selected => Seen::Quiet,
            s @ (DeviceState::ClaimedElsewhere { .. } | DeviceState::NeedsSelection) => {
                Seen::Uncontrolled { state: Some(crate::core::describe_state(s)) }
            }
            _ => Seen::Uncontrolled { state: None },
        }
    }

    /// Tells the alerts pushed so far ([`Alerts::push`]): each one its dedup lets through is logged, in the daemon's
    /// own language (a request in another one may have found it), and sent in the background when a channel is set
    /// up. Waits for nothing: the device lock `g` is let go of before anything is sent
    pub(crate) fn flush_alerts(&self, g: &mut Inner) {
        let events = g.alerts.take();
        if events.is_empty() {
            return;
        }
        let now = Instant::now();
        let device = g.current.as_ref().map_or(ANY_DEVICE, called).to_owned();
        for e in events {
            if !g.alerts.dedup.should_send(e.key(), e.cooldown(), now) {
                continue;
            }
            let (title, body) = ictl_l10n::in_own_lang(|| e.title_body(&device));
            tracing::info!("{}", ictl_l10n::log_trf!("通知：{title}", "Notification: {title}"));
            #[cfg(test)]
            self.told.lock().unwrap_or_else(PoisonError::into_inner).push((title.clone(), body.clone()));
            if self.cfg.notify.any() {
                let cfg = self.cfg.notify.clone();
                self.sends.spawn(async move {
                    ictl_notify::send(&cfg, GROUP, &title, &body).await;
                });
            }
        }
    }
}

/// What an alert calls the device `c`: its name, Android when it has none
fn called(c: &Current) -> &str {
    let name = c.info.name.trim();
    if name.is_empty() { ANY_DEVICE } else { name }
}

/// Tells each question a task left unanswered (`unanswered`: [`ictl_tasks::Tasks::unanswered`]), until the daemon
/// goes, as the iOS daemon's `tell_unanswered`
pub(crate) async fn tell_unanswered(
    daemon: Weak<Daemon>,
    mut unanswered: tokio::sync::mpsc::UnboundedReceiver<ictl_tasks::Unanswered>,
) {
    while let Some(u) = unanswered.recv().await {
        let Some(d) = daemon.upgrade() else { return };
        let mut g = d.inner.lock().await;
        g.alerts.push(Event::TaskWaiting { title: u.title, action: u.action });
        d.flush_alerts(&mut g);
    }
}

#[cfg(test)]
mod tests;
