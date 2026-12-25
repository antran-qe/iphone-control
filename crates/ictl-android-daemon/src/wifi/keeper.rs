//! Keeping the phones Wi-Fi control was turned on for within reach (spec 5, 6, 7): each round, outside the device
//! lock, the remembered addresses adb doesn't list are connected again (backing off while that fails), a phone that
//! lost its `tcpip` port is given it back when it is plugged in, and the default instance waits a while for a Wi-Fi
//! phone that blinked out before it takes another device.
//!
//! [`Keeper`] says what is due; the connections and the re-enable run in tasks of their own, their results taken at a
//! later round, as the agent's start is ([`crate::supervise`]): no network wait holds the device lock.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use ictl_android::adb::{Adb, AdbTarget, EndpointState};
use ictl_android::identity::DeviceId;
use tokio::task::JoinHandle;

use super::records::{WifiRecord, WifiRecords};
use super::{EnableError, close_port, enable_on, wait_listed};
use crate::core::{Daemon, Inner};
use crate::devices::{ADB_TIMEOUT, Found, device_label, within};
use crate::supervise::Conn;

/// The waits after a connection that failed, in a row: 10, 20, 40 s, then 60 s each time
const BACKOFF: [Duration; 4] =
    [Duration::from_secs(10), Duration::from_secs(20), Duration::from_secs(40), Duration::from_secs(60)];
/// Off the cable this long or less is the same plug-in: adbd restarting (`tcpip:`, `usb:`) drops the cable for a few
/// seconds and comes back on another adb transport
const RESTART_WINDOW: Duration = Duration::from_secs(15);
/// How often a phone found off Wi-Fi is looked at again, while no task is open
const OFF_WIFI_RETRY: Duration = Duration::from_secs(60);
/// The longest a background `connect` may take: adb's own runs up to about 10 s and finishes in the server whatever the
/// client does, so a shorter bound would only call failed what then connects
const RECONNECT_TIMEOUT: Duration = Duration::from_secs(12);

/// How connecting to a remembered address went
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ConnectOutcome {
    /// The phone remembered answers there
    Ok,
    /// Nothing usable answered
    Failed,
    /// Another phone answers there (the address was given to it): disconnected, left alone until Wi-Fi is turned back
    /// on for the phone remembered ([`Watch::stopped_until_reenabled`])
    OtherPhone,
}

/// What is known of one record
#[derive(Debug, Default)]
struct Watch {
    /// The record's address
    address: String,
    /// The earliest the next connection may be; `None`: now
    next: Option<Instant>,
    /// When the connection under way was asked for ([`Keeper::due`])
    tried: Option<Instant>,
    /// Connections that failed in a row
    failures: usize,
    /// Another phone answered at the address: not connected again until Wi-Fi is turned back on for this one (plugged
    /// in, [`Keeper::reached`]) or by hand (`wifi on`, [`Keeper::forget`]). Being on the cable alone says nothing of
    /// the address: a phone found off Wi-Fi there, or not the one controlled, isn't connected to it either
    stopped_until_reenabled: bool,
    /// The last connection didn't reach this phone
    last_connect_failed: bool,
}

impl Watch {
    fn new(address: &str) -> Self {
        Self { address: address.to_owned(), ..Self::default() }
    }
}

/// One plug-in of a remembered phone: from when it is seen on the cable until it has been seen off it longer than
/// [`RESTART_WINDOW`] (the restarts of adbd the daemon causes stay inside it). Rounds far apart on the cable don't end
/// it: none runs while requests hold the device back to back
#[derive(Debug, Default)]
struct Plug {
    /// When a round first saw the phone off the cable, since it was last on it; `None`: on it
    off_usb_since: Option<Instant>,
    /// Wi-Fi was turned back on, or tried, in this plug-in: once only (a phone that doesn't take it isn't restarted
    /// again and again), but for [`Self::off_wifi_retry`]
    reenable_tried: bool,
    /// An agent ran, or was being started, on the phone in this plug-in: turning Wi-Fi back on would end it now
    agent_started: bool,
    /// Found off Wi-Fi: looked at again from then on, while no task is open
    off_wifi_retry: Option<Instant>,
}

/// A re-enable under way: the phone, and what it gives (the address)
struct Reenabling {
    id: DeviceId,
    task: JoinHandle<Result<String, EnableError>>,
}

/// What keeps the remembered phones within reach, kept with the device ([`Inner::keeper`])
#[derive(Default)]
pub(crate) struct Keeper {
    /// By the phone's id ([`DeviceId`] as text)
    watches: HashMap<String, Watch>,
    /// The connections under way, by address
    connecting: Vec<(String, JoinHandle<ConnectOutcome>)>,
    reenabling: Option<Reenabling>,
    /// The plug-ins of the remembered phones, by id
    plugs: HashMap<String, Plug>,
    /// The device controlled now
    controlled: Option<DeviceId>,
    /// The device controlled last, and when it was last found ([`Self::recent`])
    seen: Option<(DeviceId, Instant)>,
}

impl Drop for Keeper {
    fn drop(&mut self) {
        for (_, task) in &self.connecting {
            task.abort();
        }
        if let Some(r) = &self.reenabling {
            r.task.abort();
        }
    }
}

/// Whether `found` lists the device `id` on a cable
fn on_usb(found: &Found, id: &DeviceId) -> bool {
    found.device(id).is_some_and(|d| d.endpoints.iter().any(|e| e.usb))
}

/// Whether adb lists `address` at all: usable, or not (adb then keeps the connection itself)
fn listed(found: &Found, address: &str) -> bool {
    found.devices.iter().any(|d| d.endpoints.iter().any(|e| e.serial == address))
        || found.unusable.iter().any(|e| e.serial == address)
}

impl Keeper {
    /// The addresses to connect at `now`: each record whose phone is this instance's to keep (`mine`), adb doesn't
    /// list, isn't left alone since another phone answered there, is not being connected or turned back on now (nor
    /// about to be: the phone controlled, just plugged in, [`Self::awaits_reenable`]), and whose wait since the last
    /// failure is over. Each one returned counts as tried at `now`
    pub(crate) fn due(
        &mut self,
        now: Instant,
        records: &[WifiRecord],
        found: &Found,
        mine: &dyn Fn(&DeviceId) -> bool,
    ) -> Vec<String> {
        self.watches.retain(|id, _| records.iter().any(|r| &r.id == id));
        let mut due = Vec::new();
        for record in records {
            let Some(id) = DeviceId::parse(&record.id) else { continue };
            let held = self.awaits_reenable(&id, found);
            let w = self.watches.entry(record.id.clone()).or_insert_with(|| Watch::new(&record.address));
            if w.address != record.address {
                // another address (turned back on elsewhere): what was known of the old one goes
                *w = Watch::new(&record.address);
            }
            let busy = held
                || self.connecting.iter().any(|(a, _)| a == &record.address)
                || self.reenabling.as_ref().is_some_and(|r| r.id == id);
            if busy || w.stopped_until_reenabled || w.next.is_some_and(|at| now < at) || listed(found, &record.address)
            {
                continue;
            }
            if !mine(&id) {
                continue;
            }
            w.tried = Some(now);
            due.push(record.address.clone());
        }
        due
    }

    /// How connecting to `addr` went. A failure waits [`BACKOFF`] from when it was tried; reaching the phone starts
    /// the waits over. Only the first failure in a row and the recovery after it are logged
    pub(crate) fn connected(&mut self, addr: &str, outcome: ConnectOutcome) {
        let Some((id, w)) = self.watches.iter_mut().find(|(_, w)| w.address == addr) else { return };
        let tried = w.tried.take().unwrap_or_else(Instant::now);
        match outcome {
            ConnectOutcome::Ok => {
                if w.failures > 0 {
                    tracing::info!(
                        "{}",
                        ictl_l10n::log_trf!("又连上了 {id}（{addr}）", "Reconnected to {id} ({addr})")
                    );
                }
                (w.failures, w.next, w.last_connect_failed) = (0, None, false);
            }
            ConnectOutcome::Failed | ConnectOutcome::OtherPhone => {
                if outcome == ConnectOutcome::OtherPhone {
                    tracing::warn!(
                        "{}",
                        ictl_l10n::log_trf!(
                            "{addr} 上是另一台手机，不是 {id}：已断开，在 {id} 插上 USB 重新打开 Wi-Fi 之前不再连这个地址",
                            "Another phone answers at {addr}, not {id}: disconnected, and not connected again until {id} is plugged in by USB and Wi-Fi is turned back on for it"
                        )
                    );
                    w.stopped_until_reenabled = true;
                } else if w.failures == 0 {
                    tracing::info!(
                        "{}",
                        ictl_l10n::log_trf!(
                            "连不上 {id}（{addr}），稍后重试",
                            "Couldn't connect to {id} ({addr}); retrying later"
                        )
                    );
                }
                w.next = Some(tried + BACKOFF[w.failures.min(BACKOFF.len() - 1)]);
                w.failures += 1;
                w.last_connect_failed = true;
            }
        }
    }

    /// Wi-Fi was turned back on for `id`: its address reaches it, connected from here on without waiting
    fn reached(&mut self, id: &DeviceId) {
        if let Some(w) = self.watches.get_mut(&id.to_string()) {
            (w.failures, w.next, w.last_connect_failed, w.stopped_until_reenabled) = (0, None, false, false);
        }
    }

    /// adb lists `addr`, remembered for a phone of this instance's (`mine`), as another phone's (adb connects a lost
    /// address again by itself, to whoever has it now): whether it is to be disconnected now, as
    /// [`ConnectOutcome::OtherPhone`]. Not when the record's phone is already left alone, or a connection or
    /// disconnection to `addr` is under way
    pub(crate) fn taken(&self, addr: &str, records: &[WifiRecord], mine: &dyn Fn(&DeviceId) -> bool) -> bool {
        let Some(id) = records.iter().find(|r| r.address == addr).and_then(|r| DeviceId::parse(&r.id)) else {
            return false;
        };
        let stopped = self.watches.get(&id.to_string()).is_some_and(|w| w.address == addr && w.stopped_until_reenabled);
        !stopped && !self.connecting.iter().any(|(a, _)| a == addr) && mine(&id)
    }

    /// Stops the connections under way to `addr`: Wi-Fi is being turned back on there, and a reconnection waiting for
    /// it to be listed would disconnect the new link when adbd's restart outlasts its wait
    fn stop_connecting(&mut self, addr: &str) {
        self.connecting.retain(|(a, task)| {
            let gone = a == addr;
            if gone {
                task.abort();
            }
            !gone
        });
    }

    /// The plug-ins at `now`: a remembered phone `found` on its cable stays in its plug-in unless it was seen off the
    /// cable more than [`RESTART_WINDOW`] before `now` (and not on it since): then, or without one, it starts a new
    /// one. However long since the last round, a phone seen on the cable each time stays in its plug-in. The device
    /// controlled is noted (`controlled`)
    pub(crate) fn plugged(
        &mut self,
        now: Instant,
        records: &[WifiRecord],
        found: &Found,
        controlled: Option<&DeviceId>,
    ) {
        self.controlled = controlled.cloned();
        self.plugs.retain(|id, _| records.iter().any(|r| &r.id == id));
        for record in records {
            let Some(id) = DeviceId::parse(&record.id) else { continue };
            if !on_usb(found, &id) {
                if let Some(plug) = self.plugs.get_mut(&record.id) {
                    plug.off_usb_since.get_or_insert(now);
                }
                continue;
            }
            let plug = self.plugs.entry(record.id.clone()).or_default();
            if plug.off_usb_since.take().is_some_and(|since| now.saturating_duration_since(since) > RESTART_WINDOW) {
                *plug = Plug::default();
            }
        }
    }

    /// An agent runs, or is being started, on the phone `id`: in its plug-in, turning Wi-Fi back on would end it
    pub(crate) fn agent_ran(&mut self, id: &DeviceId) {
        if let Some(plug) = self.plugs.get_mut(&id.to_string()) {
            plug.agent_started = true;
        }
    }

    /// The phone `id` is the one controlled, on its cable, just plugged in: no agent yet and Wi-Fi not tried. It is
    /// turned back on before anything else (which connects at once a phone still on port 5555), not connected plainly
    fn awaits_reenable(&self, id: &DeviceId, found: &Found) -> bool {
        self.controlled.as_ref() == Some(id)
            && on_usb(found, id)
            && self.plugs.get(&id.to_string()).is_some_and(|p| !p.reenable_tried && !p.agent_started)
    }

    /// Whether to turn Wi-Fi back on at `now` for the phone `id`, controlled and on its cable, whose address isn't
    /// listed (`wifi_listed`). Once per plug-in: at once while no agent ran in it; else when the last connection failed
    /// and no AI task is open (`task_open`: turning it on restarts adbd, which ends the agent). A phone found off Wi-Fi
    /// is looked at again every [`OFF_WIFI_RETRY`] while no task is open. Never while another re-enable is under way
    pub(crate) fn should_reenable(&self, now: Instant, id: &DeviceId, wifi_listed: bool, task_open: bool) -> bool {
        let Some(plug) = self.plugs.get(&id.to_string()) else { return false };
        if wifi_listed || self.reenabling.is_some() {
            return false;
        }
        if !plug.reenable_tried {
            let failed = self.watches.get(&id.to_string()).is_some_and(|w| w.last_connect_failed);
            return !plug.agent_started || (failed && !task_open);
        }
        plug.off_wifi_retry.is_some_and(|at| now >= at) && !task_open
    }

    /// Wi-Fi is being turned back on for `id`: tried in this plug-in
    fn tried_reenable(&mut self, id: &DeviceId) {
        if let Some(plug) = self.plugs.get_mut(&id.to_string()) {
            plug.reenable_tried = true;
            plug.off_wifi_retry = None;
        }
    }

    /// The phone `id` was found off Wi-Fi at `now`: looked at again [`OFF_WIFI_RETRY`] later. Whether it is the first
    /// time in this plug-in (no agent ran yet)
    fn found_off_wifi(&mut self, id: &DeviceId, now: Instant) -> bool {
        let Some(plug) = self.plugs.get_mut(&id.to_string()) else { return false };
        plug.off_wifi_retry = Some(now + OFF_WIFI_RETRY);
        !plug.agent_started
    }

    /// A re-enable for the phone `id` is under way: its agent isn't started meanwhile (adbd is about to restart).
    /// Another device's doesn't hold this one back
    pub(crate) fn reenabling_for(&self, id: &DeviceId) -> bool {
        self.reenabling.as_ref().is_some_and(|r| &r.id == id)
    }

    /// The device `id` is controlled, found at `now`
    pub(crate) fn controlling(&mut self, id: &DeviceId, now: Instant) {
        self.seen = Some((id.clone(), now));
    }

    /// The device controlled last when it has a record and was found less than `handoff` before `now`: the default
    /// instance waits for it rather than take another device (spec 7)
    pub(crate) fn recent(&self, now: Instant, handoff: Duration, records: &[WifiRecord]) -> Option<DeviceId> {
        let (id, at) = self.seen.as_ref()?;
        let remembered = records.iter().any(|r| r.id == id.to_string());
        (remembered && now.saturating_duration_since(*at) < handoff).then(|| id.clone())
    }

    /// Wi-Fi control of `id` is being changed by hand (`wifi on`, `wifi off`): what is known of it goes, and what runs
    /// for it is stopped
    pub(crate) fn forget(&mut self, id: &DeviceId) {
        if let Some(w) = self.watches.remove(&id.to_string()) {
            self.stop_connecting(&w.address);
        }
        if self.reenabling.as_ref().is_some_and(|r| &r.id == id) {
            let r = self.reenabling.take().expect("a re-enable");
            r.task.abort();
        }
    }

    /// The connections that ended, with how each went (one that panicked or was stopped: failed)
    async fn take_connected(&mut self) -> Vec<(String, ConnectOutcome)> {
        let (done, running): (Vec<_>, Vec<_>) =
            std::mem::take(&mut self.connecting).into_iter().partition(|(_, task)| task.is_finished());
        self.connecting = running;
        let mut outcomes = Vec::new();
        for (addr, task) in done {
            outcomes.push((addr, task.await.unwrap_or(ConnectOutcome::Failed)));
        }
        outcomes
    }

    /// The re-enable that ended, if one did
    async fn take_reenabled(&mut self) -> Option<(DeviceId, Result<String, EnableError>)> {
        if !self.reenabling.as_ref()?.task.is_finished() {
            return None;
        }
        let Reenabling { id, task } = self.reenabling.take()?;
        let outcome = task.await.unwrap_or_else(|e| {
            Err(EnableError::Failed(ictl_l10n::trf!("重新打开的任务异常：{e}", "The re-enable task failed: {e}")))
        });
        Some((id, outcome))
    }

    /// For tests: the waits after failures and the wait to look at a phone off Wi-Fi again are over, as if their time
    /// had passed
    #[cfg(test)]
    pub(crate) fn hurry(&mut self) {
        for w in self.watches.values_mut() {
            w.next = None;
        }
        for plug in self.plugs.values_mut() {
            plug.off_wifi_retry = plug.off_wifi_retry.map(|_| Instant::now());
        }
    }

    /// For tests: `by` passed with no round, as when requests hold the device back to back
    #[cfg(test)]
    pub(crate) fn later(&mut self, by: Duration) {
        for plug in self.plugs.values_mut() {
            plug.off_usb_since = plug.off_usb_since.map(|since| since - by);
        }
    }

    /// For tests: whether a connection to `addr` is under way
    #[cfg(test)]
    pub(crate) fn connecting_to(&self, addr: &str) -> bool {
        self.connecting.iter().any(|(a, t)| a == addr && !t.is_finished())
    }

    /// For tests: whether nothing is under way
    #[cfg(test)]
    pub(crate) fn idle(&self) -> bool {
        self.connecting.iter().all(|(_, t)| t.is_finished())
            && self.reenabling.as_ref().is_none_or(|r| r.task.is_finished())
    }
}

impl Daemon {
    /// The round's Wi-Fi upkeep, after the device to control was found: the connections and the re-enable that ended
    /// are taken, a remembered address adb lists as another phone's (`taken`, [`crate::devices::admit_network`]) is
    /// disconnected in the background, the addresses due are connected in the background, and the device controlled,
    /// on its cable, has Wi-Fi turned back on when [`Keeper::should_reenable`] says so
    pub(crate) async fn keep_wifi(
        &self,
        g: &mut Inner,
        records: &[WifiRecord],
        taken: &[String],
        mine: &(dyn Fn(&DeviceId) -> bool + Sync),
    ) {
        let now = Instant::now();
        for (addr, outcome) in g.keeper.take_connected().await {
            g.keeper.connected(&addr, outcome);
        }
        let reloaded;
        let mut records = records;
        if let Some((id, outcome)) = g.keeper.take_reenabled().await {
            self.reenabled(g, &id, outcome).await;
            // its address may have changed since the round read the records: the old one isn't connected
            reloaded = self.wifi.load_all();
            records = &reloaded;
        }
        let controlled = g.current.as_ref().map(|c| c.id.clone());
        g.keeper.plugged(now, records, &g.found, controlled.as_ref());
        if let Some(c) = &g.current {
            g.keeper.controlling(&c.id, now);
            if g.agent.on(&Conn::of(c)) {
                g.keeper.agent_ran(&c.id);
            }
        }
        for addr in taken {
            if !g.keeper.taken(addr, records, mine) {
                continue;
            }
            let (adb, wake, at) = (self.cfg.adb.clone(), self.wake.clone(), addr.clone());
            let task = tokio::spawn(async move {
                if let Err(e) = within(ADB_TIMEOUT, adb.disconnect(&at)).await {
                    tracing::info!("disconnecting {at} failed: {e}");
                }
                wake.notify_one();
                ConnectOutcome::OtherPhone
            });
            g.keeper.connecting.push((addr.clone(), task));
        }
        for addr in g.keeper.due(now, records, &g.found, mine) {
            let Some(id) = records.iter().find(|r| r.address == addr).and_then(|r| DeviceId::parse(&r.id)) else {
                continue;
            };
            let (adb, wake, at) = (self.cfg.adb.clone(), self.wake.clone(), addr.clone());
            let task = tokio::spawn(async move {
                let outcome = reconnect(&adb, &at, &id).await;
                wake.notify_one();
                outcome
            });
            g.keeper.connecting.push((addr, task));
        }
        self.maybe_reenable(g, records, now);
    }

    /// Spawns turning Wi-Fi back on for the device controlled, when it is on its cable and should be. The round is
    /// woken when it ends, so an agent held back for it starts at once; a phone looked at again and still off Wi-Fi
    /// doesn't wake it
    fn maybe_reenable(&self, g: &mut Inner, records: &[WifiRecord], now: Instant) {
        let Some(c) = &g.current else { return };
        let Some((usb_serial, usb_transport)) = &c.read else { return };
        let Some(record) = records.iter().find(|r| r.id == c.id.to_string()) else { return };
        let wifi_listed = g.found.device(&c.id).is_some_and(|d| d.endpoints.iter().any(|e| e.serial == record.address));
        let task_open = self.tasks.active().is_some();
        if !g.keeper.should_reenable(now, &c.id, wifi_listed, task_open) {
            return;
        }
        let held_back = g.keeper.awaits_reenable(&c.id, &g.found);
        g.keeper.tried_reenable(&c.id);
        g.keeper.stop_connecting(&record.address);
        let usb = AdbTarget::new(usb_serial.clone(), *usb_transport);
        let (adb, wake, id) = (self.cfg.adb.clone(), self.wake.clone(), c.id.clone());
        let (records, record) = (WifiRecords::new(self.cfg.wifi_dir()), record.clone());
        let task = tokio::spawn(async move {
            let outcome = reenable(&adb, &usb, &id, &records, record).await;
            if held_back || !matches!(outcome, Err(EnableError::NotOnWifi(_))) {
                wake.notify_one();
            }
            outcome
        });
        g.keeper.reenabling = Some(Reenabling { id: c.id.clone(), task });
    }

    /// Turning Wi-Fi back on for `id` ended with `outcome`. Done: logged (no alert: whoever plugged the phone in is
    /// there), and the agent of a device controlled moves to Wi-Fi. Off Wi-Fi: logged the first time in this plug-in,
    /// looked at again later. Anything else: logged, not tried again in this plug-in
    async fn reenabled(&self, g: &mut Inner, id: &DeviceId, outcome: Result<String, EnableError>) {
        let label = ictl_l10n::in_own_lang(|| device_label(&g.found.info(id)));
        let addr = match outcome {
            Ok(addr) => {
                g.keeper.reached(id);
                tracing::info!(
                    "{}",
                    ictl_l10n::log_trf!("已重新打开 {label} 的 Wi-Fi 控制", "Re-enabled Wi-Fi for {label}")
                );
                addr
            }
            Err(EnableError::NotOnWifi(_)) => {
                if g.keeper.found_off_wifi(id, Instant::now()) {
                    tracing::info!(
                        "{}",
                        ictl_l10n::log_trf!(
                            "{label} 没连 Wi-Fi，暂不重新打开 Wi-Fi 控制，记录保留",
                            "{label} isn't on Wi-Fi: Wi-Fi control isn't turned back on for now, its record is kept"
                        )
                    );
                }
                return;
            }
            Err(EnableError::Failed(e)) => {
                tracing::warn!(
                    "{}",
                    ictl_l10n::log_trf!(
                        "没能重新打开 {label} 的 Wi-Fi 控制：{e}",
                        "Couldn't turn Wi-Fi control back on for {label}: {e}"
                    )
                );
                return;
            }
        };
        if g.current.as_ref().is_some_and(|c| &c.id == id) {
            self.agent_to_wifi(g, &addr).await;
        }
    }
}

/// Connects the remembered `addr` and checks that the phone `id` answers there: once adb lists it usable (within the
/// wait `wifi on` has), its `ro.serialno`. Another phone there is disconnected; so is an address that never becomes
/// usable
async fn reconnect(adb: &Adb, addr: &str, id: &DeviceId) -> ConnectOutcome {
    if within(RECONNECT_TIMEOUT, adb.connect(addr)).await.is_err() {
        return ConnectOutcome::Failed;
    }
    let usable = wait_listed(adb, |l| {
        l.iter().find(|e| e.serial == addr && e.state == EndpointState::Device).map(AdbTarget::from)
    });
    let serial = match usable.await {
        Some(target) => within(ADB_TIMEOUT, adb.getprop(&target, "ro.serialno")).await.map(|s| s.trim().to_owned()),
        None => Err(std::io::Error::from(std::io::ErrorKind::TimedOut).into()),
    };
    let outcome = match serial {
        Ok(s) if DeviceId::Real(s.clone()) == *id => return ConnectOutcome::Ok,
        Ok(_) => ConnectOutcome::OtherPhone,
        Err(_) => ConnectOutcome::Failed,
    };
    let _ = within(ADB_TIMEOUT, adb.disconnect(addr)).await;
    outcome
}

/// Turns Wi-Fi back on for the phone `id` on the cable `usb` ([`enable_on`]): its record updated when its address
/// changed. A record that can't be updated leaves it as `wifi on` does: disconnected, a port opened here closed again
async fn reenable(
    adb: &Adb,
    usb: &AdbTarget,
    id: &DeviceId,
    records: &WifiRecords,
    record: WifiRecord,
) -> Result<String, EnableError> {
    let opened = enable_on(adb, usb, id).await?;
    if opened.address != record.address {
        let updated = WifiRecord { address: opened.address.clone(), ..record };
        if let Err(e) = records.save(&updated) {
            let _ = within(ADB_TIMEOUT, adb.disconnect(&opened.address)).await;
            let error = ictl_l10n::trf!(
                "Wi-Fi 记录没能改成新地址 {}（{e}）",
                "The Wi-Fi record couldn't be changed to the new address {} ({e})",
                opened.address
            );
            return Err(EnableError::Failed(if opened.fresh { close_port(adb, usb, error).await } else { error }));
        }
    }
    Ok(opened.address)
}

#[cfg(test)]
mod tests {
    use ictl_android::adb::Endpoint;
    use ictl_android::identity::Device;

    use super::*;

    const PHONE: &str = "0A1B2C3D4E5F";
    const OTHER: &str = "0B0B0B0B0B0B";
    const WIFI: &str = "192.0.2.10:5555";
    const OTHER_WIFI: &str = "192.0.2.11:5555";

    fn record(id: &str, address: &str) -> WifiRecord {
        WifiRecord { id: id.into(), address: address.into(), enabled_at: 1_800_000_000 }
    }

    fn id(text: &str) -> DeviceId {
        DeviceId::Real(text.into())
    }

    fn all(_: &DeviceId) -> bool {
        true
    }

    /// `found` listing the phone `serial` on a cable
    fn on_cable(serial: &str) -> Found {
        let endpoint = Endpoint {
            serial: serial.into(),
            state: EndpointState::Device,
            transport_id: Some(1),
            model: None,
            usb: true,
        };
        Found { devices: vec![Device { id: id(serial), endpoints: vec![endpoint] }], ..Found::default() }
    }

    #[test]
    fn due_returns_missing_addresses_in_scope_only() {
        let mut k = Keeper::default();
        let records = [record(PHONE, WIFI), record(OTHER, OTHER_WIFI)];
        let mine = |d: &DeviceId| d == &id(PHONE);
        assert_eq!(k.due(Instant::now(), &records, &Found::default(), &mine), [WIFI]);
    }

    #[test]
    fn due_backs_off_10_20_40_60() {
        let mut k = Keeper::default();
        let records = [record(PHONE, WIFI)];
        let none = Found::default();
        let t0 = Instant::now();
        let s = Duration::from_secs;
        let mut at = t0;
        assert_eq!(k.due(at, &records, &none, &all), [WIFI]);
        for wait in [10, 20, 40, 60, 60] {
            k.connected(WIFI, ConnectOutcome::Failed);
            assert!(k.due(at + s(wait) - Duration::from_millis(1), &records, &none, &all).is_empty(), "{wait} s");
            at += s(wait);
            assert_eq!(k.due(at, &records, &none, &all), [WIFI], "after {wait} s");
        }
        // reached: due at once the next time it is missing
        k.connected(WIFI, ConnectOutcome::Ok);
        assert_eq!(k.due(at, &records, &none, &all), [WIFI]);
    }

    #[test]
    fn other_phone_stops_reconnecting_until_reenabled() {
        let mut k = Keeper::default();
        let records = [record(PHONE, WIFI)];
        let t0 = Instant::now();
        assert_eq!(k.due(t0, &records, &Found::default(), &all), [WIFI]);
        k.connected(WIFI, ConnectOutcome::OtherPhone);
        let late = t0 + Duration::from_secs(24 * 3600);
        assert!(k.due(late, &records, &Found::default(), &all).is_empty());
        // on a cable, this phone or another, without Wi-Fi turned back on: still left alone
        assert!(k.due(late, &records, &on_cable(OTHER), &all).is_empty());
        assert!(k.due(late, &records, &on_cable(PHONE), &all).is_empty());
        // turned back on (at the same address): connected again when it is missing
        k.reached(&id(PHONE));
        assert_eq!(k.due(late, &records, &Found::default(), &all), [WIFI]);
    }

    /// Another phone took the address; this one is plugged in while controlled, and turning Wi-Fi back on finds it off
    /// Wi-Fi: the old address isn't connected, round after round, on the cable or off it
    #[test]
    fn other_phone_then_plugged_in_off_wifi_never_connects_the_old_address() {
        let t0 = Instant::now();
        let s = Duration::from_secs;
        let records = [record(PHONE, WIFI)];
        let phone = id(PHONE);
        let mut k = Keeper::default();
        assert_eq!(k.due(t0, &records, &Found::default(), &all), [WIFI]);
        k.connected(WIFI, ConnectOutcome::OtherPhone);
        k.plugged(t0 + s(1), &records, &on_cable(PHONE), Some(&phone));
        assert!(k.due(t0 + s(1), &records, &on_cable(PHONE), &all).is_empty());
        assert!(k.should_reenable(t0 + s(1), &phone, false, false));
        k.tried_reenable(&phone);
        k.found_off_wifi(&phone, t0 + s(2));
        k.agent_ran(&phone);
        for n in 1..20 {
            let at = t0 + s(60 * n);
            k.plugged(at, &records, &on_cable(PHONE), Some(&phone));
            assert!(k.due(at, &records, &on_cable(PHONE), &all).is_empty(), "round {n}");
        }
        // unplugged, a new plug-in later, not controlled: still not
        k.plugged(t0 + s(1980), &records, &Found::default(), None);
        k.plugged(t0 + s(2000), &records, &on_cable(PHONE), None);
        assert!(k.due(t0 + s(2000), &records, &on_cable(PHONE), &all).is_empty());
        assert!(k.due(t0 + s(2100), &records, &Found::default(), &all).is_empty());
    }

    #[tokio::test]
    async fn taken_and_stop_connecting() {
        let records = [record(PHONE, WIFI)];
        let mut k = Keeper::default();
        assert!(k.taken(WIFI, &records, &all));
        assert!(!k.taken(WIFI, &records, &|_: &DeviceId| false), "not this instance's");
        assert!(!k.taken(OTHER_WIFI, &records, &all), "not remembered");
        // a reconnection under way: not taken meanwhile, and stopped when Wi-Fi is turned back on there
        let task = tokio::spawn(std::future::pending::<ConnectOutcome>());
        let stopped = task.abort_handle();
        k.connecting.push((WIFI.into(), task));
        assert!(!k.taken(WIFI, &records, &all));
        k.stop_connecting(WIFI);
        assert!(k.connecting.is_empty());
        tokio::task::yield_now().await;
        assert!(stopped.is_finished(), "aborted");
        // left alone already: not again
        k.due(Instant::now(), &records, &Found::default(), &all);
        k.connected(WIFI, ConnectOutcome::OtherPhone);
        assert!(!k.taken(WIFI, &records, &all));
    }

    /// The keeper with [`PHONE`] controlled and plugged in at `t0`, after a connection to [`WIFI`] failed
    fn plugged_in(t0: Instant) -> Keeper {
        let mut k = Keeper::default();
        let records = [record(PHONE, WIFI)];
        k.due(t0, &records, &Found::default(), &all);
        k.connected(WIFI, ConnectOutcome::Failed);
        k.plugged(t0, &records, &on_cable(PHONE), Some(&id(PHONE)));
        k
    }

    #[test]
    fn reenable_once_per_plug_session() {
        let t0 = Instant::now();
        let s = Duration::from_secs;
        let records = [record(PHONE, WIFI)];
        let mut k = plugged_in(t0);
        let phone = id(PHONE);
        assert!(k.should_reenable(t0, &phone, false, false));
        k.tried_reenable(&phone);
        assert!(!k.should_reenable(t0, &phone, false, false), "once");
        // adbd restarted by it: off the cable a few seconds, back on another transport, the same plug-in
        k.plugged(t0 + s(5), &records, &Found::default(), Some(&phone));
        k.plugged(t0 + s(8), &records, &on_cable(PHONE), Some(&phone));
        assert!(!k.should_reenable(t0 + s(8), &phone, false, false), "the same plug-in");
        // unplugged longer than the restart window, then plugged in: a new one
        k.plugged(t0 + s(12), &records, &Found::default(), Some(&phone));
        k.plugged(t0 + s(30), &records, &on_cable(PHONE), Some(&phone));
        assert!(k.should_reenable(t0 + s(30), &phone, false, false));
        // its address listed, or not remembered (no plug-in): no
        assert!(!k.should_reenable(t0 + s(30), &phone, true, false));
        assert!(!Keeper::default().should_reenable(t0, &phone, false, false));
        assert!(!k.should_reenable(t0, &id(OTHER), false, false));
    }

    /// Requests hold the device back to back and no round runs for 40 s, the cable in all along: the same plug-in
    #[test]
    fn a_long_gap_between_rounds_on_the_cable_is_the_same_plug_session() {
        let t0 = Instant::now();
        let records = [record(PHONE, WIFI)];
        let mut k = plugged_in(t0);
        let phone = id(PHONE);
        assert!(k.should_reenable(t0, &phone, false, false));
        k.tried_reenable(&phone);
        let later = t0 + Duration::from_secs(40);
        k.plugged(later, &records, &on_cable(PHONE), Some(&phone));
        assert!(!k.should_reenable(later, &phone, false, false), "tried in this plug-in already");
        assert!(!k.awaits_reenable(&phone, &on_cable(PHONE)));
    }

    #[test]
    fn off_the_cable_up_to_the_restart_window_is_the_same_plug_session() {
        let t0 = Instant::now();
        let s = Duration::from_secs;
        let records = [record(PHONE, WIFI)];
        let mut k = plugged_in(t0);
        let phone = id(PHONE);
        k.tried_reenable(&phone);
        k.plugged(t0 + s(10), &records, &Found::default(), Some(&phone));
        k.plugged(t0 + s(20), &records, &on_cable(PHONE), Some(&phone));
        assert!(!k.should_reenable(t0 + s(20), &phone, false, false), "10 s off: the same plug-in");
        assert!(!k.awaits_reenable(&phone, &on_cable(PHONE)));
        // seen off again later: counted from then, not from the first time
        k.plugged(t0 + s(50), &records, &Found::default(), Some(&phone));
        k.plugged(t0 + s(60), &records, &on_cable(PHONE), Some(&phone));
        assert!(!k.should_reenable(t0 + s(60), &phone, false, false), "10 s off again: the same plug-in");
    }

    #[test]
    fn off_the_cable_past_the_restart_window_is_a_new_plug_session() {
        let t0 = Instant::now();
        let s = Duration::from_secs;
        let records = [record(PHONE, WIFI)];
        let mut k = plugged_in(t0);
        let phone = id(PHONE);
        k.tried_reenable(&phone);
        k.agent_ran(&phone);
        k.plugged(t0 + s(10), &records, &Found::default(), Some(&phone));
        // still off: counted from the first round that saw it off
        k.plugged(t0 + s(25), &records, &Found::default(), Some(&phone));
        k.plugged(t0 + s(30), &records, &on_cable(PHONE), Some(&phone));
        assert!(k.should_reenable(t0 + s(30), &phone, false, false), "20 s off: a re-enable is due again");
        assert!(k.awaits_reenable(&phone, &on_cable(PHONE)));
    }

    #[test]
    fn a_phone_just_plugged_in_is_reenabled_rather_than_connected() {
        let t0 = Instant::now();
        let records = [record(PHONE, WIFI)];
        let mut k = Keeper::default();
        k.plugged(t0, &records, &on_cable(PHONE), Some(&id(PHONE)));
        // never connected yet: turned back on at once, its address not connected plainly meanwhile
        assert!(k.should_reenable(t0, &id(PHONE), false, true), "no agent to lose, a task or not");
        assert!(k.due(t0, &records, &on_cable(PHONE), &all).is_empty());
        // not the device controlled: connected as any other
        k.plugged(t0, &records, &on_cable(PHONE), None);
        assert_eq!(k.due(t0, &records, &on_cable(PHONE), &all), [WIFI]);
    }

    #[test]
    fn reenable_waits_for_no_task_once_the_agent_started() {
        let t0 = Instant::now();
        let mut k = plugged_in(t0);
        let phone = id(PHONE);
        k.agent_ran(&phone);
        assert!(!k.should_reenable(t0, &phone, false, true));
        assert!(k.should_reenable(t0, &phone, false, false));
        // the agent started, then failed: still started in this plug-in
        assert!(!k.should_reenable(t0, &phone, false, true));
        // and the address is connected plainly
        assert_eq!(k.due(t0 + BACKOFF[0], &[record(PHONE, WIFI)], &on_cable(PHONE), &all), [WIFI]);
    }

    #[test]
    fn off_wifi_is_looked_at_again_every_minute_without_a_task() {
        let t0 = Instant::now();
        let mut k = plugged_in(t0);
        let phone = id(PHONE);
        k.tried_reenable(&phone);
        assert!(k.found_off_wifi(&phone, t0), "the first time: logged");
        k.agent_ran(&phone);
        assert!(!k.should_reenable(t0, &phone, false, false));
        let later = t0 + OFF_WIFI_RETRY;
        assert!(!k.should_reenable(later - Duration::from_millis(1), &phone, false, false));
        assert!(k.should_reenable(later, &phone, false, false));
        assert!(!k.should_reenable(later, &phone, false, true), "not while a task is open");
        k.tried_reenable(&phone);
        assert!(!k.found_off_wifi(&phone, later), "again: not logged");
        assert!(!k.should_reenable(later, &phone, false, false));
        assert!(k.should_reenable(later + OFF_WIFI_RETRY, &phone, false, false));
    }

    #[test]
    fn a_device_controlled_with_a_record_is_recent_for_the_handoff() {
        let mut k = Keeper::default();
        let t0 = Instant::now();
        let handoff = Duration::from_secs(30);
        k.controlling(&id(PHONE), t0);
        assert_eq!(k.recent(t0 + Duration::from_secs(29), handoff, &[record(PHONE, WIFI)]), Some(id(PHONE)));
        assert_eq!(k.recent(t0 + handoff, handoff, &[record(PHONE, WIFI)]), None);
        assert_eq!(k.recent(t0, handoff, &[record(OTHER, OTHER_WIFI)]), None, "no record, no wait");
        assert_eq!(k.recent(t0, Duration::ZERO, &[record(PHONE, WIFI)]), None);
    }
}
