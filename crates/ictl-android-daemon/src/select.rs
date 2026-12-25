//! Listing the devices and selecting the one this instance controls: the iOS daemon's `devices.rs`
//! (`list_devices_text`, `resolve_device`) and `switch.rs` (`select`), their words.
//!
//! A selection runs with the device lock held: nothing else runs on the device meanwhile, but install and uninstall,
//! which run without it ([`Apart`]); a switch is refused while they do, as the iOS daemon refuses it during long work.
//! Selecting a device: its lease taken first (someone else holding it is an error naming them, and nothing changes),
//! then the selection written (failing which the new lease goes and nothing changes), then the old lease let go of and
//! the new device controlled. A device not connected can be selected ahead, by its id: it is taken once it comes.
//! Beside named instances the default one may select a device but not go back to automatic (ruling R11), and not a
//! device one of them has or is getting ([`registry::may_take`], the iOS daemon's words).

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use ictl_android::identity::{Device, DeviceId};
use ictl_protocol::{Data, Delivery, DeviceInfo, Elsewhere, FailureStage, Outcome, Request, Response};

use crate::core::{CallCtx, Daemon, Inner, describe_state};
use crate::devices::{self, device_label};
use crate::dispatch::admit;
use crate::lease::{self, Claim, Lease};
use crate::registry;
use crate::state::{self, Saved};

/// How long a switch waits for a probe (another instance reading the device's details) to let go of the new device's
/// lease (the iOS daemon's `PROBE_WAIT`)
const PROBE_WAIT: Duration = Duration::from_secs(2);
const PROBE_GAP: Duration = Duration::from_millis(200);

/// Install and uninstall work under way without the device lock (the iOS daemon's `admission::Long`): a switch
/// doesn't wait for it, it is refused meanwhile
#[derive(Debug, Default)]
pub(crate) struct Apart {
    installs: AtomicUsize,
    uninstalls: AtomicUsize,
}

/// One install or uninstall under way, counted in [`Apart`] until it is dropped
#[derive(Debug)]
pub(crate) struct ApartWork {
    apart: Arc<Apart>,
    install: bool,
}

impl Apart {
    /// An install (`install`) or an uninstall under way from now on, until the returned work is dropped
    pub(crate) fn start(self: &Arc<Self>, install: bool) -> ApartWork {
        self.counter(install).fetch_add(1, Ordering::SeqCst);
        ApartWork { apart: Arc::clone(self), install }
    }

    fn counter(&self, install: bool) -> &AtomicUsize {
        if install { &self.installs } else { &self.uninstalls }
    }

    /// What is under way, for people; `None` for nothing
    fn under_way(&self) -> Option<String> {
        let mut what = Vec::new();
        if self.installs.load(Ordering::SeqCst) > 0 {
            what.push(ictl_l10n::tr!("正在安装 App", "installing an app"));
        }
        if self.uninstalls.load(Ordering::SeqCst) > 0 {
            what.push(ictl_l10n::tr!("正在卸载 App", "uninstalling an app"));
        }
        (!what.is_empty()).then(|| what.join(ictl_l10n::tr!("、", ", ")))
    }
}

impl Drop for ApartWork {
    fn drop(&mut self) {
        self.apart.counter(self.install).fetch_sub(1, Ordering::SeqCst);
    }
}

impl Daemon {
    /// `SelectDevice`: the device lock once the tasks let it through, the caller's expected device checked (the iOS
    /// daemon's `select_admitted`), then [`Self::select_device`]
    pub(crate) async fn select_admitted(
        &self,
        req: &Request,
        mut queued_at: Instant,
        mut ctx: CallCtx,
        admission: &ictl_tasks::Admission,
    ) -> Response {
        let Request::SelectDevice { device, source } = req else { unreachable!("a selection") };
        let mut g = match self.lock_admitted(&self.inner, req, admission, &mut queued_at, &mut ctx.gone, true).await {
            Ok(g) => g,
            Err(r) => return r.with_failure(Delivery::NotSent, FailureStage::Preflight),
        };
        if let Err(r) = admit(req, queued_at, &ctx, g.current.as_ref().map(|c| c.info.udid.as_str())) {
            return r.with_failure(Delivery::NotSent, FailureStage::Preflight);
        }
        let r = self.select_device(&mut g, device, source.as_deref(), ctx.peer).await;
        self.publish(&g);
        r.map_or_else(Response::error, |t| Response::text_with(t, Outcome::default()))
    }

    /// `select <device>` or `select auto`: what to tell the caller. `device` is a device's id, its name, or a part of
    /// its name (among the devices connected); a device not connected is selected ahead by its id alone. `source`
    /// (`cli`, `mcp`, `viewer`) and `peer` say who asked, in the log
    pub(crate) async fn select_device(
        &self,
        g: &mut Inner,
        device: &str,
        source: Option<&str>,
        peer: Option<u32>,
    ) -> Result<String, String> {
        let origin = select_origin(source, peer);
        let q = device.trim();
        if q.eq_ignore_ascii_case("auto") || q == ictl_l10n::tr!("自动", "automatic") {
            return self.select_auto(g, &origin);
        }
        let infos: Vec<DeviceInfo> = g.found.devices.iter().map(|d| g.found.info(&d.id)).collect();
        let (id, target, online) = match resolve_device(&infos, q) {
            Ok(i) => (g.found.devices[i].id.clone(), infos[i].clone(), true),
            Err(Unresolved::Missing(e)) => match offline_id(q) {
                Some(id) => {
                    let info = DeviceInfo { udid: id.to_string(), ..DeviceInfo::default() };
                    (id, info, false)
                }
                None => return Err(e),
            },
            Err(Unresolved::Ambiguous(e)) => return Err(e),
        };
        if let Some(u) = &self.cfg.device
            && !u.eq_ignore_ascii_case(&target.udid)
        {
            // a named instance's device is its registration's: another device is another instance
            return Err(match &self.cfg.instance {
                Some(n) => ictl_l10n::trf!(
                    "实例 {n} 登记的设备是 {u}，不换设备；别的设备用默认实例或另一个命名实例控制（iphone-control instance add）",
                    "The instance {n} is registered for {u} and doesn't switch devices; control another one from the default instance or another named instance (iphone-control instance add)"
                ),
                None => ictl_l10n::trf!(
                    "IPHONE_UDID 固定为 {u};要换设备,先改 ~/.config/iphone-control/env 里的 IPHONE_UDID,再重启守护进程",
                    "IPHONE_UDID pins {u}; to switch devices, change IPHONE_UDID in ~/.config/iphone-control/env and restart the daemon"
                ),
            });
        }
        // the default instance beside named ones: not a device one of them has or is getting
        registry::may_take(&self.cfg, &target.udid)?;
        let label = device_label(&target);
        let held = g.lease.as_ref().is_some_and(|l| l.is_for(&id));
        if online && (held || g.current.as_ref().is_some_and(|c| c.id == id)) {
            if self.persist(g, &target.udid)? {
                let target_log = ictl_l10n::in_own_lang(|| device_label(&target));
                tracing::info!(
                    "{}",
                    ictl_l10n::log_trf!(
                        "固定控制设备：{target_log}（来源：{origin}）",
                        "Pinned device: {target_log} (via {origin})"
                    )
                );
            }
            return Ok(ictl_l10n::trf!(
                "已经在控制 {label},之后固定控制这台",
                "Already controlling {label}; it stays selected from now on"
            ));
        }
        // the device of this instance: the one saved, or the one pinned (checked above to be the target), which isn't
        // saved. Its lease held is this instance's own (the iOS daemon's own-holder arm), never a switch
        let selected = self.cfg.device.is_some()
            || g.saved.selected.as_deref().is_some_and(|s| s.eq_ignore_ascii_case(&target.udid));
        if !online && g.current.is_none() && held && selected {
            return Ok(ictl_l10n::trf!(
                "已经选定 {label}（当前离线），之后固定控制这台；设备上线后会自动接管",
                "Already selected {label} (currently offline); it stays selected from now on and will take over once online"
            ));
        }
        self.refuse_during_work()?;
        // the new lease first: someone else's, nothing changes
        let lease = self.claim_for_switch(&id, &target, &label).await?;
        // then the selection on disk: not written, the new lease goes and the old device stays
        self.persist(g, &target.udid)?;
        let from_log = ictl_l10n::in_own_lang(|| current_label(g));
        let target_log = ictl_l10n::in_own_lang(|| device_label(&target));
        // the old lease goes with the new one taken
        g.lease = Some(lease);
        self.wake.notify_one();
        if online {
            let found = g.found.clone();
            self.control(g, &found, id, false).await;
            tracing::info!(
                "{}",
                ictl_l10n::log_trf!(
                    "切换设备：{from_log} → {target_log}（来源：{origin}）",
                    "Switched device: {from_log} -> {target_log} (via {origin})"
                )
            );
            return Ok(ictl_l10n::trf!(
                "已切换到 {label},之后固定控制这台。状态:{};代理起来要 5~30 秒,先用 iphone-control status 或 iphone_status 确认就绪",
                "Switched to {label}; it stays selected from now on. State: {}; the agent takes 5-30 seconds, check readiness with iphone-control status or iphone_status first",
                describe_state(&g.state)
            ));
        }
        self.set_current(g, None);
        g.agent.reset();
        (g.state, g.state_reason) = state::unpicked(&g.found, Some(&id));
        tracing::info!(
            "{}",
            ictl_l10n::log_trf!(
                "切换设备（离线预选）：{from_log} → {target_log}（来源：{origin}）",
                "Switched device (offline): {from_log} -> {target_log} (via {origin})"
            )
        );
        Ok(ictl_l10n::trf!(
            "已预选 {label}（当前离线），之后固定控制这台；设备上线后会自动接管，先用 iphone-control status 或 iphone_status 确认就绪",
            "Selected {label} (currently offline); it stays selected from now on. It will take over automatically once online; check readiness with iphone-control status or iphone_status"
        ))
    }

    /// `select auto`: the selection removed, the device chosen by the next round. Not for a pinned daemon, nor for the
    /// default instance beside named ones (the iOS daemon's `select_auto`, its words)
    fn select_auto(&self, g: &mut Inner, origin: &str) -> Result<String, String> {
        if let Some(u) = &self.cfg.device {
            return Err(ictl_l10n::trf!(
                "IPHONE_UDID 固定为 {u};要改回自动选,先从 ~/.config/iphone-control/env 里删掉它,再重启守护进程",
                "IPHONE_UDID pins {u}; to go back to automatic, remove it from ~/.config/iphone-control/env and restart the daemon"
            ));
        }
        if registry::restricted(&self.cfg) {
            return Err(ictl_l10n::tr!(
                "有命名实例时默认实例不能自动选设备（会选到别的实例的）：用 iphone-control select <UDID> 选定一台",
                "With named instances the default instance can't choose a device by itself (it could take another instance's): select one with iphone-control select <UDID>"
            )
            .into());
        }
        self.refuse_during_work()?;
        Saved::default().save(&self.cfg.state_file()).map_err(|e| not_saved(&e))?;
        g.saved = Saved::default();
        tracing::info!(
            "{}",
            ictl_l10n::log_trf!(
                "切回自动选设备（来源：{origin}）",
                "Switched to automatic device selection (via {origin})"
            )
        );
        self.wake.notify_one();
        Ok(match &g.current {
            Some(c) => ictl_l10n::trf!(
                "已改回自动选;正在控制 {},它断开时换成别的接着的设备",
                "Back to automatic; controlling {}, switches to another connected device when it disconnects",
                device_label(&c.info)
            ),
            None if g.found.devices.is_empty() => ictl_l10n::tr!(
                "已改回自动选;现在没接设备,接上后自动控制它",
                "Back to automatic; no device connected now, it takes over the next one plugged in"
            )
            .into(),
            None => ictl_l10n::tr!(
                "已改回自动选;10 秒内接管接着的设备,先用 iphone-control status 或 iphone_status 确认就绪",
                "Back to automatic; it takes over a connected device within 10 seconds, check readiness with iphone-control status or iphone_status first"
            )
            .into(),
        })
    }

    /// An install or an uninstall under way: no switch (the iOS daemon's words for long work)
    fn refuse_during_work(&self) -> Result<(), String> {
        match self.apart.under_way() {
            Some(what) => Err(ictl_l10n::trf!(
                "当前设备上{what}，没有切换；做完后再切换",
                "{what} on the current device; not switched. Switch once it is done"
            )),
            None => Ok(()),
        }
    }

    /// The selection `udid` written, on disk, or an error and nothing changed. Whether it changed; never for a pinned
    /// daemon, whose device is its `IPHONE_UDID`
    fn persist(&self, g: &mut Inner, udid: &str) -> Result<bool, String> {
        if self.cfg.device.is_some() || g.saved.selected.as_deref() == Some(udid) {
            return Ok(false);
        }
        let next = Saved { selected: Some(udid.to_owned()) };
        next.save(&self.cfg.state_file()).map_err(|e| not_saved(&e))?;
        g.saved = next;
        Ok(true)
    }

    /// The new device's lease. A probe holding it is waited for a moment; an instance holding it is an error naming it
    /// (the iOS daemon's `claim_for_switch`)
    async fn claim_for_switch(&self, id: &DeviceId, target: &DeviceInfo, label: &str) -> Result<Lease, String> {
        self.claim_waiting(id, target, label, held_by).await
    }

    /// The lease of `id` (`target`, `label` for people): a probe holding it is waited for a moment; an instance
    /// holding it is `held(label, instance)`
    pub(crate) async fn claim_waiting(
        &self,
        id: &DeviceId,
        target: &DeviceInfo,
        label: &str,
        held: fn(&str, &str) -> String,
    ) -> Result<Lease, String> {
        let deadline = Instant::now() + PROBE_WAIT;
        loop {
            match self.claim(id, self.holder(target)).await {
                Ok(Claim::Got(l)) => return Ok(l),
                Ok(Claim::Held(Some(h))) if h.instance_name().is_some_and(|n| n != self.cfg.instance_name()) => {
                    return Err(held(label, h.instance_name().unwrap_or_default()));
                }
                Ok(Claim::Held(_)) if Instant::now() < deadline => tokio::time::sleep(PROBE_GAP).await,
                Ok(Claim::Held(_)) => {
                    return Err(ictl_l10n::trf!(
                        "{label} 正被另一个进程使用，稍后再试",
                        "{label} is in use by another process; try again shortly"
                    ));
                }
                Err(e) => return Err(ictl_l10n::trf!("拿不到 {label} 的租约：{e}", "Can't take {label}'s lease: {e}")),
            }
        }
    }

    /// `ListDevices`: the devices adb reaches, the one controlled marked, who else controls the others, how to switch;
    /// with `links`, how each is reached, and the devices as data. The iOS daemon's `list_devices_text`, its words,
    /// without its per-device auto-unlock list: how to save a PIN and how to turn auto-unlock back on, said once at
    /// the end. The network connections no one turned on Wi-Fi control for ([`crate::devices::Found::ignored_wifi`])
    /// are named last, with how to use one
    pub(crate) fn list_devices_text(&self, g: &Inner, links: bool) -> (String, Option<Data>) {
        let found = &g.found.devices;
        let data = links.then(|| Data::Devices {
            devices: found.iter().map(|d| devices::listed_device(d, &g.found.info(&d.id))).collect(),
        });
        let pinned = self.cfg.device.clone().or_else(|| g.saved.selected.clone());
        if found.is_empty() {
            let mut text = match pinned {
                Some(p) => ictl_l10n::trf!("没有接着设备(选定的是 {p})", "No device connected (selected: {p})"),
                None => ictl_l10n::tr!("没有接着设备", "No device connected").into(),
            };
            if let Some(note) = ignored_wifi(g) {
                text.push('\n');
                text.push_str(&note);
            }
            return (text, data);
        }
        let current = g.current.as_ref().map(|c| &c.id);
        // another instance's: its lease says so
        let elsewhere = |id: &DeviceId| {
            let h = lease::holder(&self.cfg.devices_dir(), id)?;
            h.instance_name().filter(|n| *n != self.cfg.instance_name()).map(|n| Elsewhere::Controlled(n.to_owned()))
        };
        let no_auto = self.cfg.instance.is_some() || registry::restricted(&self.cfg);
        let mode = match (&self.cfg.device, &pinned) {
            (Some(u), _) => ictl_l10n::trf!("IPHONE_UDID 固定为 {u}", "IPHONE_UDID pins {u}"),
            (None, Some(p)) => ictl_l10n::trf!("选定了 {p}", "{p} selected"),
            (None, None) if no_auto => ictl_l10n::tr!(
                "没选定(有命名实例时默认实例不自动选)",
                "none selected (beside named instances the default instance doesn't choose one by itself)"
            )
            .into(),
            (None, None) => ictl_l10n::tr!(
                "自动选(正在控制的那台断开才换)",
                "automatic (switches only when the controlled one disconnects)"
            )
            .into(),
        };
        let mut lines = vec![ictl_l10n::trf!("接着 {} 台,{mode}:", "{} connected, {mode}:", found.len())];
        let mut free = false;
        for d in found {
            let controlled = current == Some(&d.id);
            let mark = if controlled { ictl_l10n::tr!("→ 正在控制 ", "→ controlled ") } else { "  " };
            let other = if controlled { None } else { elsewhere(&d.id) };
            free |= !controlled && other.is_none();
            let by = other.map(|e| ictl_l10n::trf!("（{}）", " ({})", e.describe())).unwrap_or_default();
            let mut label = device_label(&g.found.info(&d.id));
            if links {
                label.push_str(" · ");
                label.push_str(link_label(d));
            }
            lines.push(format!("{mark}{label}{by}"));
        }
        // nothing to switch to when every other device is another instance's
        if self.cfg.device.is_none() && found.len() > 1 && free {
            let switch = if no_auto {
                ictl_l10n::tr!(
                    "切换:iphone-control select 或 iphone_select_device 工具(UDID 或设备名)",
                    "Switch: iphone-control select or the iphone_select_device tool (UDID or device name)"
                )
            } else {
                ictl_l10n::tr!(
                    "切换:iphone-control select 或 iphone_select_device 工具(UDID 或设备名),auto 改回自动选",
                    "Switch: iphone-control select or the iphone_select_device tool (UDID or device name), auto to go back to automatic"
                )
            };
            lines.push(switch.into());
        }
        lines.push(
            ictl_l10n::tr!(
                "自动解锁：iphone-control passcode set 保存 PIN；失败后被停用的，运行 iphone-control unlock-reset 恢复",
                "auto-unlock: save a PIN with iphone-control passcode set; if a failure turned it off, run iphone-control unlock-reset"
            )
            .into(),
        );
        lines.extend(ignored_wifi(g));
        (lines.join("\n"), data)
    }
}

/// The network connections adb lists that Wi-Fi control wasn't turned on for here, ignored, and how to use one;
/// `None` when there are none
fn ignored_wifi(g: &Inner) -> Option<String> {
    let ignored = &g.found.ignored_wifi;
    (!ignored.is_empty()).then(|| {
        ictl_l10n::trf!(
            "忽略了没用 wifi on 打开的网络连接：{}；要经 Wi-Fi 控制，用 USB 接上这台手机，运行 iphone-control wifi on",
            "Ignored network connections not turned on with wifi on: {}; to control the phone over Wi-Fi, plug it in by USB and run iphone-control wifi on",
            ignored.join(ictl_l10n::tr!("、", ", "))
        )
    })
}

/// How `device` is reached now (its first link: a cable first), as the iOS daemon's `link_label` says it; an emulator
/// is one of its own
fn link_label(device: &Device) -> &'static str {
    let links = devices::links(device);
    match links.first().map(String::as_str) {
        Some("emulator") => ictl_l10n::tr!("模拟器", "emulator"),
        Some("wifi") => ictl_l10n::tr!("经 Wi-Fi", "via Wi-Fi"),
        _ if links.iter().any(|l| l == "wifi") => ictl_l10n::tr!("USB（Wi-Fi 也可用）", "USB (Wi-Fi also available)"),
        _ => "USB",
    }
}

/// Why [`resolve_device`] found no device
pub(crate) enum Unresolved {
    /// None connected is it: it may be selected ahead by its id ([`offline_id`])
    Missing(String),
    /// Several are
    Ambiguous(String),
}

/// The device `query` names among `devices` (the iOS daemon's `resolve_device`, its words): its id (in any case), its
/// whole name, else the one name holding it (in any case)
pub(crate) fn resolve_device(devices: &[DeviceInfo], query: &str) -> Result<usize, Unresolved> {
    let q = query.trim();
    let listed = || devices.iter().map(device_label).collect::<Vec<_>>().join(ictl_l10n::tr!("、", ", "));
    if devices.is_empty() {
        return Err(Unresolved::Missing(ictl_l10n::tr!("没有接着设备", "No device connected").into()));
    }
    if let Some(i) = devices.iter().position(|d| d.udid.eq_ignore_ascii_case(q)) {
        return Ok(i);
    }
    let by_name: Vec<usize> = (0..devices.len()).filter(|&i| devices[i].name == q).collect();
    let hits = if by_name.is_empty() {
        let lq = q.to_lowercase();
        (0..devices.len()).filter(|&i| !lq.is_empty() && devices[i].name.to_lowercase().contains(&lq)).collect()
    } else {
        by_name
    };
    match hits[..] {
        [i] => Ok(i),
        [] => Err(Unresolved::Missing(ictl_l10n::trf!(
            "没有接着「{q}」,接着的有 {}",
            "“{q}” is not connected; connected are {}",
            listed()
        ))),
        _ => Err(Unresolved::Ambiguous(ictl_l10n::trf!(
            "「{q}」对上了不止一台:{};用 UDID 指定",
            "“{q}” matches more than one device: {}; use the UDID",
            hits.iter().map(|&i| device_label(&devices[i])).collect::<Vec<_>>().join(ictl_l10n::tr!("、", ", "))
        ))),
    }
}

/// The device a query not connected names, when it is written as a device's id: `emulator:<AVD>`, or a serial (6 or
/// more letters and digits, a digit among them). A name, or an adb serial (`emulator-5554`, an address), is none: it
/// is looked for among the devices connected alone (as the iOS daemon selects ahead only a UDID)
pub(crate) fn offline_id(query: &str) -> Option<DeviceId> {
    let id = DeviceId::parse(query)?;
    let ok = match &id {
        DeviceId::Emulator(avd) => avd.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c)),
        DeviceId::Real(serial) => {
            serial.len() >= 6
                && serial.chars().all(|c| c.is_ascii_alphanumeric())
                && serial.chars().any(|c| c.is_ascii_digit())
        }
    };
    ok.then_some(id)
}

fn held_by(label: &str, by: &str) -> String {
    ictl_l10n::trf!(
        "{label} 由实例 {by} 控制，不能切换过去",
        "{label} is controlled by the instance {by}; can't switch to it"
    )
}

/// The selection not written (the iOS daemon's words, with Android's file)
fn not_saved(e: &std::io::Error) -> String {
    ictl_l10n::trf!(
        "选定的设备没能写进 android-state.json（{e}），没有切换",
        "The selected device couldn't be written to android-state.json ({e}); not switched"
    )
}

/// Who asked for a switch, for the log (the iOS daemon's `select_origin`)
fn select_origin(source: Option<&str>, peer: Option<u32>) -> String {
    match (source.map(str::trim).filter(|s| !s.is_empty()), peer) {
        (Some(src), Some(pid)) => format!("{src} pid {pid}"),
        (Some(src), None) => src.to_owned(),
        (None, Some(pid)) => format!("pid {pid}"),
        (None, None) => ictl_l10n::log_tr!("未知来源", "unknown caller").into(),
    }
}

/// The device controlled, or selected, for the log
fn current_label(g: &Inner) -> String {
    match (&g.current, &g.saved.selected) {
        (Some(c), _) => device_label(&c.info),
        (None, Some(s)) => s.clone(),
        (None, None) => ictl_l10n::tr!("无", "none").into(),
    }
}

#[cfg(test)]
mod tests;
