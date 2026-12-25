//! Android control over Wi-Fi (`adb tcpip`): what is remembered of each phone turned on for it, which network
//! connections count, and which one the agent uses. See the Wi-Fi spec (`docs/superpowers/specs/2026-12-25-android-wifi-tcpip-design.md`).
//!
//! `wifi on`, `wifi off` and `wifi list` (spec 3, 8, 9) are answered here, with the device lock held, the target
//! chosen as the iOS daemon's `wifi_target` chooses it (`ictl-daemon/src/wifi.rs`), in its words. Turning it on goes
//! through the cable: the phone's Wi-Fi address read, adbd restarted on port 5555 unless it listens there already, the
//! address connected and checked to be this phone, then remembered. Turning it off forgets it first, then closes the
//! port when the phone can be reached, and never waits for a phone that can't.

mod keeper;
pub(crate) mod records;

pub(crate) use keeper::Keeper;

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ictl_android::adb::{Adb, AdbError, AdbTarget, Endpoint, EndpointState};
use ictl_android::identity::DeviceId;
use ictl_android::wifi::{IP_CMD, TCP_PORT_PROP, WIFI_PORT, address, parse_ipv4};
use ictl_protocol::{Delivery, DeviceInfo, DeviceState, FailureStage, Outcome, Request, Response};

use crate::core::{CallCtx, Current, Daemon, Inner};
use crate::devices::{ADB_TIMEOUT, device_label, within};
use crate::dispatch::admit;
use crate::lease::{self, Lease};
use crate::registry;
use crate::select::{Unresolved, offline_id, resolve_device};
use records::WifiRecord;

/// The longest wait for the phone to be listed again on the cable after adbd restarts, and for its Wi-Fi address to be
/// listed as usable once connected
const LISTED_WAIT: Duration = Duration::from_secs(10);
/// How often adb's list is read meanwhile
const POLL: Duration = Duration::from_millis(200);

impl Daemon {
    /// `Wifi` and `WifiList`: the device lock once the tasks let it through (`wifi on` is refused while an AI task
    /// runs, `wifi off` isn't: `ictl_tasks`), the caller's expected device and connection checked, then the handler
    pub(crate) async fn wifi_admitted(
        &self,
        req: &Request,
        mut queued_at: Instant,
        mut ctx: CallCtx,
        admission: &ictl_tasks::Admission,
    ) -> Response {
        let mut g = match self.lock_admitted(&self.inner, req, admission, &mut queued_at, &mut ctx.gone, true).await {
            Ok(g) => g,
            Err(r) => return r.with_failure(Delivery::NotSent, FailureStage::Preflight),
        };
        if let Err(r) = admit(req, queued_at, &ctx, g.current.as_ref().map(|c| c.info.udid.as_str())) {
            return r.with_failure(Delivery::NotSent, FailureStage::Preflight);
        }
        if let Err(m) = self.check_endpoint(&g, ctx.expect_endpoint.as_deref()) {
            return Response::error(m).with_failure(Delivery::NotSent, FailureStage::Preflight);
        }
        let r = match req {
            Request::WifiList => Ok(self.wifi_list(&g)),
            Request::Wifi { udid, on: true } => self.wifi_on(&mut g, udid.as_deref()).await,
            Request::Wifi { udid, on: false } => self.wifi_off(&mut g, udid.as_deref()).await,
            _ => unreachable!("a Wi-Fi request"),
        };
        self.publish(&g);
        r.map_or_else(Response::error, |t| Response::text_with(t, Outcome::default()))
    }

    /// `wifi on [device]` (spec 3): what to tell the caller. The phone must be on the cable, usable; an emulator is
    /// refused. Once it is reached over Wi-Fi and remembered, a phone controlled here has its agent started there
    pub(crate) async fn wifi_on(&self, g: &mut Inner, query: Option<&str>) -> Result<String, String> {
        if let Some(q) = query.map(str::trim)
            && let Some(DeviceId::Emulator(_)) = DeviceId::parse(q)
        {
            return Err(emulator_refused(q));
        }
        let id = self.wifi_target(g, query, true)?;
        if let DeviceId::Emulator(_) = id {
            return Err(emulator_refused(&id.to_string()));
        }
        self.wifi_scope(&id)?;
        let info = g.found.info(&id);
        let label = device_label(&info);
        // held across the whole change: nothing else starts on the phone meanwhile
        let _lease = self.wifi_lease(g, &id, &info, &label).await?;
        let usb = usb_target(g, &id)?;
        // turned on by hand from here: a re-enable or a connection under way for it goes
        g.keeper.forget(&id);
        let opened = enable_on(&self.cfg.adb, &usb, &id).await?;
        let addr = opened.address;
        let record = WifiRecord { id: id.to_string(), address: addr.clone(), enabled_at: unix_now() };
        if let Err(e) = self.wifi.save(&record) {
            // not remembered, it would be ignored: not left connected, nor the port left open by this call
            let _ = within(ADB_TIMEOUT, self.cfg.adb.disconnect(&addr)).await;
            let error = ictl_l10n::trf!(
                "Wi-Fi 记录没能写下（{e}），没有打开 Wi-Fi 控制",
                "The Wi-Fi record couldn't be written ({e}); Wi-Fi control isn't on"
            );
            return Err(if opened.fresh { close_port(&self.cfg.adb, &usb, error).await } else { error });
        }
        let log_label = ictl_l10n::in_own_lang(|| device_label(&info));
        tracing::info!(
            "{}",
            ictl_l10n::log_trf!("已打开 {log_label} 的 Wi-Fi 控制", "Enabled Wi-Fi control for {log_label}")
        );
        if g.current.as_ref().is_some_and(|c| c.id == id) {
            self.agent_to_wifi(g, &addr).await;
        }
        self.wake.notify_one();
        Ok([
            ictl_l10n::trf!(
                "已打开 {label} 的 Wi-Fi 控制，地址 {addr}，可以拔线了。",
                "Enabled Wi-Fi control for {label}, at {addr}. You can unplug the cable."
            ),
            ictl_l10n::tr!(
                "adb tcpip 在局域网上打开了 5555 端口，不加密（仍要已允许的 RSA 密钥）。只在可信的网络里用；用 iphone-control wifi off 关闭。",
                "adb tcpip opens port 5555 on the LAN, unencrypted (the RSA key you allowed is still needed). Use it on a trusted network only; turn it off with iphone-control wifi off."
            )
            .to_owned(),
            ictl_l10n::tr!(
                "手机重启或换了网络后，用 USB 接一次，守护进程会重新打开。",
                "If the phone restarts or changes network, plug it in by USB once and the daemon turns it back on."
            )
            .to_owned(),
        ]
        .join("\n"))
    }

    /// `wifi off [device]` (spec 8): the record removed first, then the port closed (`usb:`) when the phone is reached
    /// (the cable, else Wi-Fi) and the address disconnected. A phone that can't be reached isn't waited for
    pub(crate) async fn wifi_off(&self, g: &mut Inner, query: Option<&str>) -> Result<String, String> {
        let id = self.wifi_target(g, query, false)?;
        self.wifi_scope(&id)?;
        let info = g.found.info(&id);
        let label = device_label(&info);
        let _lease = self.wifi_lease(g, &id, &info, &label).await?;
        g.keeper.forget(&id);
        let record = self.wifi.get(&id);
        self.wifi.remove(&id).map_err(|e| {
            ictl_l10n::trf!(
                "Wi-Fi 记录没能删掉（{e}），Wi-Fi 控制还开着",
                "The Wi-Fi record couldn't be removed ({e}); Wi-Fi control is still on"
            )
        })?;
        let device = g.found.device(&id);
        let usb = device.and_then(|d| d.endpoints.iter().find(|e| e.usb)).map(AdbTarget::from);
        let wifi =
            record.as_ref().and_then(|r| device?.endpoints.iter().find(|e| e.serial == r.address)).map(AdbTarget::from);
        let only_wifi = usb.is_none() && g.current.as_ref().is_some_and(|c| c.id == id);
        let adb = &self.cfg.adb;
        // before the address goes: the phone may be reached there alone
        let closed = match usb.or(wifi) {
            Some(target) => match within(ADB_TIMEOUT, adb.usb(&target)).await {
                Ok(()) => true,
                Err(e) => {
                    tracing::info!("closing port {WIFI_PORT} on {id} failed: {e}");
                    false
                }
            },
            None => false,
        };
        if let Some(r) = &record
            && let Err(e) = within(ADB_TIMEOUT, adb.disconnect(&r.address)).await
        {
            tracing::info!("disconnecting {} failed: {e}", r.address);
        }
        if only_wifi {
            // a deliberate cut, as the iOS daemon's `offline`: the device let go of now (the state published says so at
            // once), its going away never told
            g.alerts.offline.let_go(&id);
            self.round(g).await;
        }
        let log_label = ictl_l10n::in_own_lang(|| device_label(&info));
        tracing::info!(
            "{}",
            ictl_l10n::log_trf!("已关闭 {log_label} 的 Wi-Fi 控制", "Disabled Wi-Fi control for {log_label}")
        );
        self.wake.notify_one();
        let mut lines = vec![ictl_l10n::trf!("已关闭 {label} 的 Wi-Fi 控制", "Disabled Wi-Fi control for {label}")];
        if only_wifi {
            lines.push(
                ictl_l10n::tr!(
                    "它只经 Wi-Fi 控制，现在离线了；用 USB 接上就能接着控制。",
                    "It was controlled over Wi-Fi only, so it is offline now; plug it in by USB to control it again."
                )
                .into(),
            );
        }
        if !closed {
            lines.push(
                ictl_l10n::tr!(
                    "手机上的 5555 端口会在它下次重启时关闭。",
                    "Port 5555 on the phone closes at its next reboot."
                )
                .into(),
            );
        }
        Ok(lines.join("\n"))
    }

    /// `wifi list` (spec 9): each record in this instance's scope, `<id> · <address> · <how it is>`
    pub(crate) fn wifi_list(&self, g: &Inner) -> String {
        let lines: Vec<String> = self
            .wifi
            .load_all()
            .into_iter()
            .filter_map(|r| {
                let id = DeviceId::parse(&r.id)?;
                self.wifi_scope(&id).ok()?;
                let elsewhere = lease::holder(&self.cfg.devices_dir(), &id)
                    .and_then(|h| h.instance_name().map(str::to_owned))
                    .filter(|n| n != self.cfg.instance_name());
                let connected = g.found.device(&id).is_some_and(|d| d.endpoints.iter().any(|e| e.serial == r.address));
                let state = match elsewhere {
                    Some(by) => ictl_l10n::trf!("由实例 {by} 控制", "held by the instance {by}"),
                    None if connected => ictl_l10n::tr!("经 Wi-Fi 连着", "connected over Wi-Fi").into(),
                    None => ictl_l10n::tr!("连不上", "not reachable").into(),
                };
                Some(format!("{} · {} · {state}", r.id, r.address))
            })
            .collect();
        if lines.is_empty() {
            return ictl_l10n::tr!("尚未为任何设备打开 Wi-Fi 控制", "Wi-Fi control is off for all devices").into();
        }
        lines.join("\n")
    }

    /// The device a Wi-Fi change is for (the iOS daemon's `wifi_target`): the one `query` names (its id, or a name as
    /// `select` resolves it; for `wifi off` also a phone remembered, connected or not); else the one pinned or
    /// selected; else the one controlled; else, for `wifi off`, the only phone remembered; else the only one on a cable
    fn wifi_target(&self, g: &Inner, query: Option<&str>, on: bool) -> Result<DeviceId, String> {
        let records = if on { Vec::new() } else { self.wifi.load_all() };
        if let Some(q) = query.map(str::trim).filter(|q| !q.is_empty()) {
            let named = records.iter().find(|r| r.id.eq_ignore_ascii_case(q)).and_then(|r| DeviceId::parse(&r.id));
            if let Some(id) = named {
                return Ok(id);
            }
            let infos: Vec<DeviceInfo> = g.found.devices.iter().map(|d| g.found.info(&d.id)).collect();
            let e = match resolve_device(&infos, q) {
                Ok(i) => return Ok(g.found.devices[i].id.clone()),
                Err(Unresolved::Ambiguous(e)) => return Err(e),
                Err(Unresolved::Missing(e)) => e,
            };
            let Some(id) = offline_id(q) else { return Err(e) };
            // a device out of this instance's reach: said so before whether it is here
            self.wifi_scope(&id)?;
            return Err(if on {
                // turning it on is done over USB: a phone that isn't plugged in is the usual reason it isn't here
                ictl_l10n::trf!(
                    "设备 {q} 没有经 USB 接着：打开 Wi-Fi 控制要先用数据线连接这台手机（iphone-control devices 查看接着的设备）",
                    "Device {q} isn't connected by USB: plug this phone in to enable Wi-Fi control (iphone-control devices lists the connected ones)"
                )
            } else {
                ictl_l10n::trf!(
                    "没有找到设备 {q}；用 iphone-control devices 或 iphone-control wifi list 查看设备 ID",
                    "Device {q} was not found. See iphone-control devices or iphone-control wifi list for its ID"
                )
            });
        }
        let fixed = self.cfg.device.as_deref().or(g.saved.selected.as_deref()).and_then(|p| DeviceId::parse(p.trim()));
        let current = g.current.as_ref().map(|c| c.id.clone());
        let only_record = || {
            let mut mine =
                records.iter().filter_map(|r| DeviceId::parse(&r.id)).filter(|id| self.wifi_scope(id).is_ok());
            match (mine.next(), mine.next()) {
                (Some(id), None) => Some(id),
                _ => None,
            }
        };
        let only_cabled = || {
            let mut cabled = g.found.devices.iter().filter(|d| d.endpoints.iter().any(|e| e.usb));
            match (cabled.next(), cabled.next()) {
                (Some(d), None) => Some(d.id.clone()),
                _ => None,
            }
        };
        fixed
            .or(current)
            .or_else(only_record)
            .or_else(only_cabled)
            .ok_or_else(|| ictl_l10n::tr!("请指定设备 ID", "Specify the device ID").into())
    }

    /// A pinned instance changes its own device's Wi-Fi control alone; the default instance beside named ones not a
    /// device one of them has or is getting (the iOS daemon's `wifi_scope`, its words)
    fn wifi_scope(&self, id: &DeviceId) -> Result<(), String> {
        let udid = id.to_string();
        if let Some(pin) = &self.cfg.device
            && !pin.eq_ignore_ascii_case(&udid)
        {
            return Err(ictl_l10n::trf!(
                "本实例固定控制 {pin}，不能更改 {udid} 的 Wi-Fi 控制",
                "This instance is pinned to {pin} and cannot change Wi-Fi control for {udid}"
            ));
        }
        registry::may_take(&self.cfg, &udid)
    }

    /// The device's lease for the length of the change: this instance's own (`None`), or taken now and let go of with
    /// the one returned. Another instance holding it is an error naming it
    async fn wifi_lease(
        &self,
        g: &Inner,
        id: &DeviceId,
        info: &DeviceInfo,
        label: &str,
    ) -> Result<Option<Lease>, String> {
        if g.lease.as_ref().is_some_and(|l| l.is_for(id)) {
            return Ok(None);
        }
        self.claim_waiting(id, info, label, held_elsewhere).await.map(Some)
    }

    /// The device controlled was just reached over Wi-Fi at `addr`: its agent (on the cable) is let go of and the
    /// agent's connection is the Wi-Fi one from now on, so the next round starts the agent there (spec 3 step 8). An
    /// agent already on that connection stays. Not listed after all: nothing changes here, the round puts the agent
    /// where the device is (its Wi-Fi connection first once it is, the cable's connection gone with adbd's restart)
    async fn agent_to_wifi(&self, g: &mut Inner, addr: &str) {
        let Ok(listed) = within(ADB_TIMEOUT, self.cfg.adb.devices()).await else { return };
        let Some(wifi) = listed.iter().find(|e| e.serial == addr && e.state == EndpointState::Device) else { return };
        let Some(c) = g.current.as_ref() else { return };
        if c.serial == wifi.serial && c.transport_id == wifi.transport_id {
            return;
        }
        // the cable: adbd may have restarted on it, under another transport
        let read = c.read.as_ref().and_then(|(serial, _)| {
            listed.iter().find(|e| e.usb && &e.serial == serial && e.state == EndpointState::Device)
        });
        let next = Current {
            id: c.id.clone(),
            serial: wifi.serial.clone(),
            transport_id: wifi.transport_id,
            read: read.map(|e| (e.serial.clone(), e.transport_id)),
            info: c.info.clone(),
            props: c.props.clone(),
        };
        g.agent.reset();
        g.state = DeviceState::WdaStarting { last_error: None };
        self.set_current(g, Some(next));
    }
}

/// What [`enable_on`] gave
pub(crate) struct Opened {
    /// Where adb reaches the phone now: `<ip>:5555`
    pub(crate) address: String,
    /// Port 5555 was opened by this call (`tcpip:` sent): to be closed again when what follows fails ([`close_port`])
    pub(crate) fresh: bool,
}

/// Why [`enable_on`] failed, in words for people
pub(crate) enum EnableError {
    /// The phone has no Wi-Fi address: nothing was changed on it
    NotOnWifi(String),
    Failed(String),
}

impl From<EnableError> for String {
    fn from(e: EnableError) -> Self {
        match e {
            EnableError::NotOnWifi(m) | EnableError::Failed(m) => m,
        }
    }
}

/// Turn adb over Wi-Fi on for the phone `id`, reached on the cable at `usb`: its Wi-Fi address read, adbd restarted on
/// port 5555 unless it listens there already (then waited for on the cable again), the address connected and waited
/// for, and checked to be this phone (another one there is disconnected). A step after the port was opened here that
/// fails closes it again ([`close_port`]): never left open without saying so. A `tcpip:` that errors may still have
/// restarted adbd on the port: once the phone is back on the cable, a port of 5555 carries on as opened here, and a
/// port that can't be read is said to be maybe open
pub(crate) async fn enable_on(adb: &Adb, usb: &AdbTarget, id: &DeviceId) -> Result<Opened, EnableError> {
    let unread = |e: AdbError| {
        EnableError::Failed(ictl_l10n::trf!("经 USB 读手机失败：{e}", "Reading the phone over USB failed: {e}"))
    };
    // `ip` exits non-zero without a wlan0: no address either way
    let out = adb.shell(usb, IP_CMD, ADB_TIMEOUT).await.map_err(unread)?;
    let Some(ip) = parse_ipv4(&out.text()) else {
        return Err(EnableError::NotOnWifi(
            ictl_l10n::tr!(
                "手机没连 Wi-Fi（wlan0 上没有地址）：连上 Wi-Fi 后重试",
                "The phone isn't on Wi-Fi (no address on wlan0): connect it to a Wi-Fi network and try again"
            )
            .into(),
        ));
    };
    let address = address(ip);
    let port = within(ADB_TIMEOUT, adb.getprop(usb, TCP_PORT_PROP)).await.map_err(unread)?;
    let fresh = port.trim() != WIFI_PORT.to_string();
    if !fresh {
        return connect_checked(adb, usb, id, &address, false)
            .await
            .map(|()| Opened { address, fresh })
            .map_err(EnableError::Failed);
    }
    if let Err(e) = adb.tcpip(usb, WIFI_PORT).await {
        let error = ictl_l10n::trf!(
            "没能让手机在 {WIFI_PORT} 端口上接受 adb：{e}",
            "Couldn't have the phone accept adb on port {WIFI_PORT}: {e}"
        );
        // adbd may have restarted on the port all the same: what it says once it is back on the cable decides
        match port_after_failed_tcpip(adb, usb).await {
            Some(port) if port == WIFI_PORT.to_string() => {}
            Some(_) => return Err(EnableError::Failed(error)),
            None => {
                let open = ictl_l10n::tr!(
                    "手机上的 5555 端口可能仍开着，直到运行 iphone-control wifi off 或手机下次重启。",
                    "Port 5555 on the phone may stay open until iphone-control wifi off or its next reboot."
                );
                return Err(EnableError::Failed(format!("{error}\n{open}")));
            }
        }
    }
    match connect_checked(adb, usb, id, &address, true).await {
        Ok(()) => Ok(Opened { address, fresh }),
        Err(e) => Err(EnableError::Failed(close_port(adb, usb, e).await)),
    }
}

/// The port adbd listens on (`TCP_PORT_PROP`, trimmed) after `tcpip:` failed on the cable `usb`: read once the phone
/// is listed usable on the cable again (by its serial, adbd may be on another transport), waited for up to
/// [`LISTED_WAIT`]. `None` when it isn't back or can't be read
async fn port_after_failed_tcpip(adb: &Adb, usb: &AdbTarget) -> Option<String> {
    let cable = wait_listed(adb, |l| {
        l.iter().find(|e| e.serial == usb.serial() && e.state == EndpointState::Device).map(AdbTarget::from)
    })
    .await?;
    let port = within(ADB_TIMEOUT, adb.getprop(&cable, TCP_PORT_PROP)).await;
    port.inspect_err(|e| tracing::info!("reading {TCP_PORT_PROP} after tcpip failed: {e}"))
        .ok()
        .map(|p| p.trim().to_owned())
}

/// The phone at `usb` reached at `addr` and checked to be `id`. `restarted`: adbd was just restarted on the port,
/// waited for on the cable, and the connection tried again while it starts to listen
async fn connect_checked(adb: &Adb, usb: &AdbTarget, id: &DeviceId, addr: &str, restarted: bool) -> Result<(), String> {
    if restarted {
        let usable = |l: &[Endpoint]| l.iter().any(|e| e.serial == usb.serial() && e.state == EndpointState::Device);
        if wait_listed(adb, |l| usable(l).then_some(())).await.is_none() {
            return Err(ictl_l10n::tr!(
                "手机的 adb 重启后 10 秒内没有经 USB 回来：重新插线后重试",
                "The phone didn't come back on USB within 10 s of its adb restarting: plug it in again and retry"
            )
            .into());
        }
    }
    let deadline = Instant::now() + LISTED_WAIT;
    loop {
        match within(ADB_TIMEOUT, adb.connect(addr)).await {
            Ok(()) => break,
            Err(_) if restarted && Instant::now() < deadline => tokio::time::sleep(POLL).await,
            Err(e) => return Err(ictl_l10n::trf!("连不上 {addr}：{e}", "Couldn't connect to {addr}: {e}")),
        }
    }
    let listed = wait_listed(adb, |l| {
        l.iter().find(|e| e.serial == addr && e.state == EndpointState::Device).map(AdbTarget::from)
    });
    let Some(target) = listed.await else {
        let _ = within(ADB_TIMEOUT, adb.disconnect(addr)).await;
        return Err(ictl_l10n::trf!(
            "{addr} 10 秒内没有变成可用，已断开：确认手机和这台电脑在同一网络后重试",
            "{addr} wasn't usable within 10 s and was disconnected: check that the phone and this computer are on the same network, then retry"
        ));
    };
    let serial = within(ADB_TIMEOUT, adb.getprop(&target, "ro.serialno")).await.map(|s| s.trim().to_owned());
    match serial {
        Ok(s) if DeviceId::Real(s.clone()) == *id => Ok(()),
        other => {
            let _ = within(ADB_TIMEOUT, adb.disconnect(addr)).await;
            Err(match other {
                Ok(s) => ictl_l10n::trf!(
                    "{addr} 上是另一台设备（{s}，不是 {id}），已断开：检查手机的 Wi-Fi 后重试",
                    "Another device answers at {addr} ({s}, not {id}) and was disconnected: check the phone's Wi-Fi and retry"
                ),
                Err(e) => ictl_l10n::trf!(
                    "读不出 {addr} 上是哪台设备（{e}），已断开",
                    "Couldn't read which device answers at {addr} ({e}); disconnected"
                ),
            })
        }
    }
}

/// Turning Wi-Fi on failed (`error`) after port 5555 was opened: closed again with `usb:` on the phone's cable (found
/// again by its serial, adbd may be on another transport), once and bounded. `error`, with what stays open when it
/// couldn't be
pub(crate) async fn close_port(adb: &Adb, usb: &AdbTarget, error: String) -> String {
    let closed = async {
        let listed = within(ADB_TIMEOUT, adb.devices()).await.ok()?;
        let cable = listed.iter().find(|e| e.serial == usb.serial() && e.state == EndpointState::Device)?;
        within(ADB_TIMEOUT, adb.usb(AdbTarget::from(cable)))
            .await
            .inspect_err(|e| tracing::info!("closing port {WIFI_PORT} failed: {e}"))
            .ok()
    };
    if closed.await.is_some() {
        return error;
    }
    let open = ictl_l10n::tr!(
        "手机上的 5555 端口仍开着，直到运行 iphone-control wifi off 或手机下次重启。",
        "Port 5555 on the phone stays open until iphone-control wifi off or its next reboot."
    );
    format!("{error}\n{open}")
}

/// What `found` gives once adb lists it, read every [`POLL`] for up to [`LISTED_WAIT`]; `None` past that
async fn wait_listed<T>(adb: &Adb, found: impl Fn(&[Endpoint]) -> Option<T>) -> Option<T> {
    let deadline = Instant::now() + LISTED_WAIT;
    loop {
        if let Ok(listed) = within(ADB_TIMEOUT, adb.devices()).await
            && let Some(t) = found(&listed)
        {
            return Some(t);
        }
        if Instant::now() >= deadline {
            return None;
        }
        tokio::time::sleep(POLL).await;
    }
}

/// Where the device `id` is reached on the cable, usable; why not, for people
fn usb_target(g: &Inner, id: &DeviceId) -> Result<AdbTarget, String> {
    if let Some(e) = g.found.device(id).and_then(|d| d.endpoints.iter().find(|e| e.usb)) {
        return Ok(AdbTarget::from(e));
    }
    let serial = id.to_string();
    if g.found.unusable.iter().any(|e| e.usb && e.serial == serial) {
        return Err(ictl_l10n::trf!(
            "{serial} 经 USB 接着但还不能用：在手机上允许 USB 调试后重试",
            "{serial} is on USB but not usable yet: allow USB debugging on the phone and retry"
        ));
    }
    Err(ictl_l10n::trf!(
        "请用 USB 连接要启用的手机（{serial}）",
        "Connect this phone ({serial}) by USB to enable Wi-Fi control"
    ))
}

fn emulator_refused(id: &str) -> String {
    ictl_l10n::trf!(
        "Wi-Fi 控制只用于真机：模拟器（{id}）本来就经这台电脑的 adb 连着",
        "Wi-Fi control is for phones: an emulator ({id}) is reached through this computer's adb already"
    )
}

/// Another instance holds the device: changed from there
fn held_elsewhere(label: &str, by: &str) -> String {
    ictl_l10n::trf!(
        "{label} 由实例 {by} 控制，到那个实例里改它的 Wi-Fi 控制",
        "{label} is controlled by the instance {by}; change its Wi-Fi control from that instance"
    )
}

fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or_default()
}

#[cfg(test)]
mod tests;
