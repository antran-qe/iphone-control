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

/// How connecting to a remembered address went
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ConnectOutcome {
    /// The phone remembered answers there
    Ok,
    /// Nothing usable answered
    Failed,
    /// Another phone answers there (the address was given to it): disconnected, left alone until the phone remembered
    /// is plugged in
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
    /// Another phone answered at the address: not connected again until this one is seen on the cable
    stopped_until_usb: bool,
    /// The last connection didn't reach this phone
    last_connect_failed: bool,
    /// The cable's adb transport Wi-Fi was turned back on through, or tried and failed on: not again on it
    reenabled_on: Option<u64>,
    /// The cable's adb transport the phone was found off Wi-Fi on: tried again there only once the agent started and
    /// no task is open
    off_wifi_on: Option<u64>,
}

impl Watch {
    fn new(address: &str) -> Self {
        Self { address: address.to_owned(), ..Self::default() }
    }
}

/// A re-enable under way: the phone, the cable's transport it goes through, and what it gives (the address)
struct Reenabling {
    id: DeviceId,
    usb_transport: Option<u64>,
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
    /// list, isn't left alone until it is plugged in, is not being connected or turned back on now, and whose wait
    /// since the last failure is over. Each one returned counts as tried at `now`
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
            let w = self.watches.entry(record.id.clone()).or_insert_with(|| Watch::new(&record.address));
            if w.address != record.address {
                // another address (turned back on elsewhere): what was known of the old one goes
                *w = Watch { reenabled_on: w.reenabled_on, off_wifi_on: w.off_wifi_on, ..Watch::new(&record.address) };
            }
            if w.stopped_until_usb && on_usb(found, &id) {
                w.stopped_until_usb = false;
            }
            let busy = self.connecting.iter().any(|(a, _)| a == &record.address)
                || self.reenabling.as_ref().is_some_and(|r| r.id == id);
            if busy || w.stopped_until_usb || w.next.is_some_and(|at| now < at) || listed(found, &record.address) {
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
                            "{addr} 上是另一台手机，不是 {id}：已断开，{id} 下次插上 USB 之前不再连这个地址",
                            "Another phone answers at {addr}, not {id}: disconnected, and not connected again until {id} is plugged in by USB"
                        )
                    );
                    w.stopped_until_usb = true;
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

    /// Whether to turn Wi-Fi back on for the phone `id`, on the cable now on adb's transport `usb_transport`: it is
    /// remembered, its address isn't listed (`wifi_listed`), the last connection to it failed, it wasn't turned back
    /// on (or tried) on this cable connection already, and either no agent was started on it yet
    /// (`agent_started_on_this_usb`: turning it on restarts adbd, which ends the agent) or no AI task is open
    /// (`task_open`). Found off Wi-Fi on this connection, it waits for the agent to start first. Never while a
    /// connection to it or another re-enable is under way
    pub(crate) fn should_reenable(
        &self,
        id: &DeviceId,
        usb_transport: Option<u64>,
        wifi_listed: bool,
        agent_started_on_this_usb: bool,
        task_open: bool,
    ) -> bool {
        let Some(w) = self.watches.get(&id.to_string()) else { return false };
        if self.reenabling.is_some() || self.connecting.iter().any(|(a, _)| a == &w.address) {
            return false;
        }
        if w.off_wifi_on == usb_transport && !agent_started_on_this_usb {
            return false;
        }
        !wifi_listed
            && w.last_connect_failed
            && w.reenabled_on != usb_transport
            && (!agent_started_on_this_usb || !task_open)
    }

    /// A re-enable is under way: the agent isn't started on the cable meanwhile (adbd is about to restart)
    pub(crate) fn reenabling(&self) -> bool {
        self.reenabling.is_some()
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
            self.connecting.retain(|(a, task)| {
                let gone = a == &w.address;
                if gone {
                    task.abort();
                }
                !gone
            });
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
    async fn take_reenabled(&mut self) -> Option<(DeviceId, Option<u64>, Result<String, EnableError>)> {
        if !self.reenabling.as_ref()?.task.is_finished() {
            return None;
        }
        let Reenabling { id, usb_transport, task } = self.reenabling.take()?;
        let outcome = task.await.unwrap_or_else(|e| {
            Err(EnableError::Failed(ictl_l10n::trf!("重新打开的任务异常：{e}", "The re-enable task failed: {e}")))
        });
        Some((id, usb_transport, outcome))
    }

    /// For tests: the waits after failures are over, as if their time had passed
    #[cfg(test)]
    pub(crate) fn hurry(&mut self) {
        for w in self.watches.values_mut() {
            w.next = None;
        }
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
    /// are taken, the addresses due are connected in the background, and the device controlled, on its cable, has
    /// Wi-Fi turned back on when [`Keeper::should_reenable`] says so
    pub(crate) async fn keep_wifi(
        &self,
        g: &mut Inner,
        records: &[WifiRecord],
        mine: &(dyn Fn(&DeviceId) -> bool + Sync),
    ) {
        let now = Instant::now();
        for (addr, outcome) in g.keeper.take_connected().await {
            g.keeper.connected(&addr, outcome);
        }
        let reloaded;
        let mut records = records;
        if let Some((id, usb_transport, outcome)) = g.keeper.take_reenabled().await {
            self.reenabled(g, &id, usb_transport, outcome).await;
            // its address may have changed since the round read the records: the old one isn't connected
            reloaded = self.wifi.load_all();
            records = &reloaded;
        }
        if let Some(c) = &g.current {
            g.keeper.controlling(&c.id, now);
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
        self.maybe_reenable(g, records);
    }

    /// Spawns turning Wi-Fi back on for the device controlled, when it is on its cable and should be
    fn maybe_reenable(&self, g: &mut Inner, records: &[WifiRecord]) {
        let Some(c) = &g.current else { return };
        let Some((usb_serial, usb_transport)) = &c.read else { return };
        let Some(record) = records.iter().find(|r| r.id == c.id.to_string()) else { return };
        let wifi_listed = g.found.device(&c.id).is_some_and(|d| d.endpoints.iter().any(|e| e.serial == record.address));
        let agent_started = g.agent.on(&Conn::of(c));
        let task_open = self.tasks.active().is_some();
        if !g.keeper.should_reenable(&c.id, *usb_transport, wifi_listed, agent_started, task_open) {
            return;
        }
        let usb = AdbTarget::new(usb_serial.clone(), *usb_transport);
        let (adb, wake, id) = (self.cfg.adb.clone(), self.wake.clone(), c.id.clone());
        let (records, record) = (WifiRecords::new(self.cfg.wifi_dir()), record.clone());
        let task = tokio::spawn(async move {
            let outcome = reenable(&adb, &usb, &id, &records, record).await;
            wake.notify_one();
            outcome
        });
        g.keeper.reenabling = Some(Reenabling { id: c.id.clone(), usb_transport: *usb_transport, task });
    }

    /// Turning Wi-Fi back on for `id`, through the cable on adb's transport `usb_transport`, ended with `outcome`. Done:
    /// logged (no alert: whoever plugged the phone in is there), and the agent of a device controlled moves to Wi-Fi.
    /// Off Wi-Fi: logged once for this cable connection, tried again later. Anything else: not again on this connection
    async fn reenabled(
        &self,
        g: &mut Inner,
        id: &DeviceId,
        usb_transport: Option<u64>,
        outcome: Result<String, EnableError>,
    ) {
        let label = ictl_l10n::in_own_lang(|| device_label(&g.found.info(id)));
        let Some(w) = g.keeper.watches.get_mut(&id.to_string()) else { return };
        let addr = match outcome {
            Ok(addr) => {
                w.reenabled_on = usb_transport;
                (w.failures, w.next, w.last_connect_failed, w.off_wifi_on) = (0, None, false, None);
                tracing::info!(
                    "{}",
                    ictl_l10n::log_trf!("已重新打开 {label} 的 Wi-Fi 控制", "Re-enabled Wi-Fi for {label}")
                );
                addr
            }
            Err(EnableError::NotOnWifi(_)) => {
                if w.off_wifi_on != usb_transport {
                    w.off_wifi_on = usb_transport;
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
                w.reenabled_on = usb_transport;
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
    if within(ADB_TIMEOUT, adb.connect(addr)).await.is_err() {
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
    fn other_phone_stops_reconnecting_until_usb() {
        let mut k = Keeper::default();
        let records = [record(PHONE, WIFI)];
        let t0 = Instant::now();
        assert_eq!(k.due(t0, &records, &Found::default(), &all), [WIFI]);
        k.connected(WIFI, ConnectOutcome::OtherPhone);
        let late = t0 + Duration::from_secs(24 * 3600);
        assert!(k.due(late, &records, &Found::default(), &all).is_empty());
        // another phone on the cable doesn't count
        assert!(k.due(late, &records, &on_cable(OTHER), &all).is_empty());
        assert_eq!(k.due(late, &records, &on_cable(PHONE), &all), [WIFI]);
    }

    /// The keeper after a connection to [`WIFI`] failed
    fn failed_once() -> Keeper {
        let mut k = Keeper::default();
        k.due(Instant::now(), &[record(PHONE, WIFI)], &Found::default(), &all);
        k.connected(WIFI, ConnectOutcome::Failed);
        k
    }

    #[test]
    fn reenable_once_per_usb_connection() {
        let mut k = failed_once();
        let phone = id(PHONE);
        assert!(k.should_reenable(&phone, Some(1), false, false, false));
        k.watches.get_mut(PHONE).unwrap().reenabled_on = Some(1);
        assert!(!k.should_reenable(&phone, Some(1), false, false, false));
        assert!(k.should_reenable(&phone, Some(3), false, false, false));
        // its address listed, or never failed, or not remembered: no
        assert!(!k.should_reenable(&phone, Some(3), true, false, false));
        assert!(!Keeper::default().should_reenable(&phone, Some(3), false, false, false));
        assert!(!k.should_reenable(&id(OTHER), Some(3), false, false, false));
    }

    #[test]
    fn reenable_waits_for_no_task_once_the_agent_started() {
        let k = failed_once();
        let phone = id(PHONE);
        assert!(!k.should_reenable(&phone, Some(1), false, true, true));
        assert!(k.should_reenable(&phone, Some(1), false, true, false));
        assert!(k.should_reenable(&phone, Some(1), false, false, true));
    }

    #[test]
    fn off_wifi_is_tried_again_only_once_the_agent_started() {
        let mut k = failed_once();
        let phone = id(PHONE);
        k.watches.get_mut(PHONE).unwrap().off_wifi_on = Some(1);
        assert!(!k.should_reenable(&phone, Some(1), false, false, false), "the agent starts first");
        assert!(k.should_reenable(&phone, Some(1), false, true, false));
        assert!(!k.should_reenable(&phone, Some(1), false, true, true));
        // plugged in again
        assert!(k.should_reenable(&phone, Some(2), false, false, false));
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
