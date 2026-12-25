//! The daemon's shared state and the supervision round that finds the device (the agent's supervision is in
//! [`crate::supervise`], how a request is answered in `dispatch.rs`).
//!
//! [`Daemon`] is shared (`Arc`) by every connection. What concerns the device is behind one async lock (`Inner`):
//! requests that act on it take turns. The snapshot `Request::Daemon` returns is kept apart, so it is answered
//! at once even while a request holds the device.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use ictl_android::adb::AdbTarget;
use ictl_android::identity::{Device, DeviceId};
use ictl_behavior::Caches;
use ictl_protocol::{DaemonSnapshot, DeviceInfo, DeviceState, InstanceIdentity, Link};
use ictl_tasks::Tasks;
use tokio::sync::{Mutex, Notify, watch};

use crate::apps::Installed;
use crate::devices::{self, Found, Pick, PropsCache};
use crate::lease::{self, Claim, Holder, Lease};
use crate::mjpeg::MjpegRoute;
use crate::notify::{Alerts, Sends};
use crate::secrets::Secrets;
use crate::select::Apart;
use crate::state::{self, Saved};
use crate::supervise::{self, Conn, Launch, Supervisor};
use crate::unlock::Unlock;
use crate::wifi::Keeper;
use crate::wifi::records::WifiRecords;
use crate::{Config, registry};

pub use crate::supervise::TICK;
/// Rounds in a row the device list can't be had before the device counts as gone (adb restarting is a blip), as the
/// iOS daemon's `LIST_ERRORS_OFFLINE`
const LIST_ERRORS_OFFLINE: u32 = 3;
/// An action that waited in the queue longer than this is dropped (the iOS daemon's `STALE`)
pub const STALE: Duration = Duration::from_secs(30);
/// The longest long press or swipe, in seconds (the iOS daemon's `MAX_GESTURE_SECONDS`)
pub const MAX_GESTURE_SECONDS: f64 = 10.0;
/// The longest wait for the screen to settle or an element to show, in ms: it holds the device lock (the iOS
/// daemon's `MAX_WAIT_MS`)
pub const MAX_WAIT_MS: u64 = 30_000;

/// What comes with one request (the request's options in [`ictl_protocol::RequestEnvelope`]), as the iOS daemon's
/// `CallCtx` (`ictl-daemon/src/core.rs`)
#[derive(Default)]
pub struct CallCtx {
    /// Fires when the caller goes away. A request still waiting for the device isn't carried out; one already
    /// running is finished
    pub gone: Option<tokio::sync::oneshot::Receiver<()>>,
    /// Not carried out unless this device is the one controlled
    pub expect_udid: Option<String>,
    /// The connection to the device ([`DaemonSnapshot::endpoint_id`]) the caller saw: not carried out on another
    pub expect_endpoint: Option<String>,
    /// The display a coordinate was measured on
    pub expect_view: Option<String>,
    /// The token of the task this request belongs to ([`ictl_protocol::RequestMeta::task`])
    pub task: Option<String>,
    /// The task's step it belongs to
    pub task_step: Option<u64>,
    /// The process that sent it (the socket's peer), when the system says
    pub peer: Option<u32>,
    /// A poll that gives way to actions
    pub background: bool,
    /// A screen stream for a page in low-bandwidth mode
    pub low_bandwidth: bool,
    /// Someone watches the screen
    pub watched: bool,
}

/// The device controlled now
pub(crate) struct Current {
    pub(crate) id: DeviceId,
    /// The adb serial of the agent's connection: the one its shell runs on, which every input goes through
    /// ([`devices::agent_endpoint`]: Wi-Fi when it was turned on, else the cable). It changes with the port or the
    /// address, the id doesn't
    pub(crate) serial: String,
    /// adb's transport of that serial: new at every connection (an emulator restarted on the same port gets another)
    pub(crate) transport_id: Option<u64>,
    /// The cable (serial and adb's transport) while the device is plugged in: reads go there ([`Self::read_target`]).
    /// `None` without one
    pub(crate) read: Option<(String, Option<u64>)>,
    pub(crate) info: DeviceInfo,
    /// Its system properties, as read when it was found
    pub(crate) props: BTreeMap<String, String>,
}

impl Current {
    /// Where reads go: the cable while there is one, else the agent's connection
    pub(crate) fn read_target(&self) -> AdbTarget {
        match &self.read {
            Some((serial, transport)) => AdbTarget::new(serial.clone(), *transport),
            None => AdbTarget::new(self.serial.clone(), self.transport_id),
        }
    }
}

/// What only one request at a time may use: the device and what is known of it
pub(crate) struct Inner {
    pub(crate) state: DeviceState,
    /// Why, when that is more than the state says ([`DaemonSnapshot::state_reason`])
    pub(crate) state_reason: Option<String>,
    /// Controlled now: found, and its lease held
    pub(crate) current: Option<Current>,
    /// This instance's device lease. Kept while a device pinned or selected is away, so it is this instance's again
    /// when it comes back
    pub(crate) lease: Option<Lease>,
    /// What adb reached at the last round
    pub(crate) found: Found,
    props_cache: PropsCache,
    /// Rounds in a row the device list couldn't be had
    list_errors: u32,
    /// What is kept across restarts ([`Config::state_file`])
    pub(crate) saved: Saved,
    /// The agent on the device controlled
    pub(crate) agent: Supervisor,
    /// What the tools remember of the screen between calls; forgotten with the device
    pub(crate) cache: Caches,
    /// What is known of the lock screen ([`crate::unlock`]); forgotten with the device
    pub(crate) unlock: Unlock,
    /// The passcode files and the records of auto-unlock disabled, under [`Config::root`]
    pub(crate) secrets: Secrets,
    /// The packages installed ([`crate::tools::apps::installed`]); forgotten with the device
    pub(crate) apps: Installed,
    /// The alerts found and not yet told, and what was told ([`crate::notify`])
    pub(crate) alerts: Alerts,
    /// What keeps the phones Wi-Fi control was turned on for within reach ([`crate::wifi::Keeper`])
    pub(crate) keeper: Keeper,
}

pub struct Daemon {
    pub cfg: Config,
    pub(crate) inner: Mutex<Inner>,
    /// The latest published state, as `Request::Daemon` reports it (filled in when asked: identity, maintenance)
    snap: watch::Sender<DaemonSnapshot>,
    /// Tasks being opened now ([`DaemonSnapshot::task_opening`])
    pub(crate) task_opening: AtomicUsize,
    /// New at every start ([`InstanceIdentity::boot_id`])
    boot_id: String,
    /// Asks for a supervision round now (adb's device list changed, an agent's start ended)
    pub(crate) wake: Arc<Notify>,
    /// How the agent is started ([`supervise::real_launch`])
    pub(crate) launch: Launch,
    /// The AI tasks: who may act on the device while one runs
    pub(crate) tasks: Tasks,
    /// Actions waiting for the device lock: a background check gives way to them
    pub(crate) waiting: AtomicUsize,
    /// Told when an action starts waiting for the device lock
    pub(crate) give_way: Notify,
    /// When the last action on the device ended
    pub(crate) last_action: std::sync::Mutex<Option<Instant>>,
    /// Counts the connections to a device: one more each time the device controlled, or the agent's connection to it
    /// ([`Current::serial`]), changes; the read route moving doesn't count. A request that arrived on one isn't
    /// carried out on the next ([`Daemon::endpoint_id`])
    pub(crate) attachment: AtomicU64,
    /// Held by the install running: installs queue among themselves (an APK goes to the same place on the device)
    pub(crate) installing: Arc<Mutex<()>>,
    /// Installs and uninstalls under way without the device lock: no switch meanwhile ([`crate::select`])
    pub(crate) apart: Arc<Apart>,
    /// Where the control page's picture comes from now ([`Inner::mjpeg_route`]), set by [`Self::publish`]: a stream
    /// on the route before ends when it changes ([`crate::mjpeg`])
    pub(crate) mjpeg_route: watch::Sender<Option<MjpegRoute>>,
    /// The alerts being sent ([`Self::flush_alerts`]), waited for a moment on shutdown
    pub(crate) sends: Sends,
    /// The phones Wi-Fi control was turned on for ([`Config::wifi_dir`], shared by every instance)
    pub(crate) wifi: WifiRecords,
    /// The words of every alert told, (title, body): what this crate's tests check
    #[cfg(test)]
    pub(crate) told: std::sync::Mutex<Vec<(String, String)>>,
    /// What install and uninstall reach in this crate's tests ([`crate::tools::apps::Remote`])
    #[cfg(test)]
    pub(crate) fake_remote: Arc<crate::tools::apps::FakeRemote>,
}

impl Daemon {
    /// A daemon for `cfg`. Fails when the saved selection can't be read ([`Saved::load_checked`]): started without it,
    /// the daemon could take another device
    pub fn try_new(cfg: Config) -> std::io::Result<Arc<Self>> {
        let saved = Saved::load_checked(&cfg.state_file())?;
        let tasks = Tasks::load(Some(cfg.data_dir.join("tasks")));
        Ok(Self::with_saved(cfg, saved, supervise::real_launch(), tasks))
    }

    /// For tests: an agent's start never ends
    #[cfg(test)]
    pub(crate) fn new(cfg: Config) -> Arc<Self> {
        Self::with_launch(cfg, Arc::new(|_, _, _| Box::pin(std::future::pending())))
    }

    /// For tests: the agent started by `launch`, the tasks kept in memory alone
    #[cfg(test)]
    pub(crate) fn with_launch(cfg: Config, launch: Launch) -> Arc<Self> {
        let saved = Saved::load_checked(&cfg.state_file()).expect("the saved selection");
        Self::with_saved(cfg, saved, launch, Tasks::load(None))
    }

    fn with_saved(cfg: Config, saved: Saved, launch: Launch, tasks: Tasks) -> Arc<Self> {
        let first = DaemonSnapshot {
            version: Some(env!("CARGO_PKG_VERSION").into()),
            pid: Some(std::process::id()),
            state: DeviceState::Absent,
            pinned: cfg.device.clone().or_else(|| saved.selected.clone()),
            pinned_by_env: cfg.device.is_some(),
            notify_configured: cfg.notify.any(),
            ..Default::default()
        };
        let secrets = Secrets::new(&cfg.root);
        migrate_unlock_disabled(&secrets);
        let wifi = WifiRecords::new(cfg.wifi_dir());
        Arc::new(Self {
            cfg,
            inner: Mutex::new(Inner {
                state: DeviceState::Absent,
                state_reason: None,
                current: None,
                lease: None,
                found: Found::default(),
                props_cache: PropsCache::new(),
                list_errors: 0,
                saved,
                agent: Supervisor::default(),
                cache: Caches::default(),
                unlock: Unlock::default(),
                secrets,
                apps: Installed::default(),
                alerts: Alerts::new(Instant::now()),
                keeper: Keeper::default(),
            }),
            snap: watch::channel(first).0,
            task_opening: AtomicUsize::new(0),
            boot_id: uuid::Uuid::new_v4().to_string(),
            wake: Arc::new(Notify::new()),
            launch,
            tasks,
            waiting: AtomicUsize::new(0),
            give_way: Notify::new(),
            last_action: std::sync::Mutex::new(None),
            attachment: AtomicU64::new(0),
            installing: Arc::new(Mutex::new(())),
            apart: Arc::default(),
            mjpeg_route: watch::channel(None).0,
            sends: Sends::default(),
            wifi,
            #[cfg(test)]
            told: std::sync::Mutex::default(),
            #[cfg(test)]
            fake_remote: Arc::default(),
        })
    }

    /// Which daemon this is, as `Request::Daemon` reports it
    pub fn identity(&self) -> InstanceIdentity {
        InstanceIdentity {
            name: self.cfg.instance_name().to_owned(),
            id: self.cfg.instance_id.clone(),
            data_dir: self.cfg.data_dir.clone(),
            root: self.cfg.root.clone(),
            registry: registry::android_registry_dir(&self.cfg),
            socket: self.cfg.socket.clone(),
            boot_id: self.boot_id.clone(),
            selection_generation: 0,
        }
    }

    /// The snapshot `Request::Daemon` returns: the published state, with what is read at the time of asking
    pub fn snapshot(&self) -> DaemonSnapshot {
        let mut s = self.snap.borrow().clone();
        s.maintenance = self.cfg.maintenance_active();
        s.instance = Some(self.identity());
        s.task_opening = self.task_opening.load(Ordering::SeqCst);
        // read when asked, files of a few bytes: a device saved or reset by hand shows at once
        let id = s.device.as_ref().and_then(|d| DeviceId::parse(&d.udid));
        if let Some(id) = id {
            let secrets = Secrets::new(&self.cfg.root);
            s.auto_unlock = secrets.has_passcode(&id);
            s.unlock_disabled = secrets.flag(&id).is_disabled();
        }
        s
    }

    /// The connection to the device controlled now, as the snapshot publishes it ([`DaemonSnapshot::endpoint_id`]):
    /// new at every start and every connection. `None` without a device
    pub(crate) fn endpoint_id(&self, g: &Inner) -> Option<String> {
        g.current.as_ref().map(|_| self.endpoint_of(self.attachment.load(Ordering::SeqCst)))
    }

    /// The endpoint id of the connection counted `attachment` ([`Self::attachment`])
    pub(crate) fn endpoint_of(&self, attachment: u64) -> String {
        format!("{}:{attachment}", self.boot_id)
    }

    /// The device controlled from now on (`None`: none). Another device, or the agent's connection to the same one
    /// another (or again), is another connection; the read route moving alone isn't. On another connection what was
    /// read of the screen is forgotten, and a task on the device looks again before it acts
    pub(crate) fn set_current(&self, g: &mut Inner, next: Option<Current>) {
        let before = g.current.as_ref().map(Conn::of);
        if before != next.as_ref().map(Conn::of) {
            self.attachment.fetch_add(1, Ordering::SeqCst);
            g.cache = Caches::default();
            g.unlock = Unlock::default();
            g.apps = Installed::default();
            // a task on this device (back after a while away, too) looks again; one on another ends ([`Self::publish`])
            if let Some(next) = &next {
                self.tasks.connection_changed(&next.info.udid);
                g.alerts.controlling(&next.id);
            }
        }
        g.current = next;
    }

    // ------------------------------------------------------------------ supervision

    /// One supervision round: every [`TICK`], and when adb's device list changes. Skipped while a request holds the
    /// device, or an update holds the maintenance lease. Returns whether it ran (one asked for that couldn't take the
    /// device is asked for again shortly, see `server.rs`)
    pub async fn tick(self: Arc<Self>) -> bool {
        let _maintenance = match self.cfg.maintenance_shared() {
            Ok(lease) => lease,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return true,
            Err(e) => {
                tracing::warn!(
                    "{}",
                    ictl_l10n::log_trf!(
                        "获取维护共享锁失败（非升级占用）：{e}",
                        "Failed to acquire shared maintenance lock (not held by an update): {e}"
                    )
                );
                return true;
            }
        };
        let Ok(mut g) = self.inner.try_lock() else { return false };
        self.round(&mut g).await;
        self.supervise(&mut g).await;
        self.watch(&mut g);
        self.publish(&g);
        self.flush_alerts(&mut g);
        true
    }

    /// Finds the devices, picks the one to control and takes its lease
    pub(crate) async fn round(&self, g: &mut Inner) {
        let mut found = match devices::discover(&self.cfg.adb, &mut g.props_cache).await {
            Ok(found) => {
                g.list_errors = 0;
                found
            }
            Err(e) => {
                g.list_errors += 1;
                tracing::debug!(
                    "{}",
                    ictl_l10n::log_trf!(
                        "列设备失败（第 {} 次）：{e}",
                        "Listing devices failed (attempt {}): {e}",
                        g.list_errors
                    )
                );
                if g.list_errors < LIST_ERRORS_OFFLINE {
                    return;
                }
                Found { warnings: vec![e.to_string()], ..Found::default() }
            }
        };
        // a network connection no one turned on here drives nothing: not picked, not in a state's reason
        let records = self.wifi.load_all();
        let taken = devices::admit_network(&mut found, &records);
        let restricted = registry::restricted(&self.cfg);
        let fixed = self.cfg.device.is_some() || g.saved.selected.is_some();
        // a Wi-Fi phone controlled a moment ago is waited for a while before another device is taken (spec 7)
        let recent = g.keeper.recent(Instant::now(), self.cfg.wifi_handoff, &records);
        let held = g.current.as_ref().map(|c| c.id.clone()).or_else(|| recent.clone());
        let wait_for = recent.filter(|id| found.device(id).is_none());
        let pinned = self.cfg.device.as_deref();
        let reservations = registry::reservations(&self.cfg);
        let reserved = |id: &DeviceId| reservations.as_ref().is_some_and(|s| s.reserved_by(&id.to_string()).is_some());
        let selected = g.saved.selected.as_deref();
        match devices::pick(&found.devices, pinned, selected, held.as_ref(), restricted, &reserved, wait_for.as_ref()) {
            Pick::Device(id) => self.control(g, &found, id, !fixed && !restricted).await,
            Pick::NeedsSelection => {
                self.let_go(g);
                g.state = DeviceState::NeedsSelection;
                g.state_reason = state::join_reasons(found.warnings.iter().cloned());
            }
            Pick::Waiting => {
                self.let_go(g);
                (g.state, g.state_reason) = state::unpicked(&found, None);
            }
            Pick::Offline(id) => {
                // pinned or selected: the device stays this instance's while it is away (its lease kept)
                self.set_current(g, None);
                g.agent.reset();
                if g.lease.as_ref().is_some_and(|l| !l.is_for(&id)) {
                    self.let_go(g);
                }
                (g.state, g.state_reason) = state::unpicked(&found, Some(&id));
            }
        }
        g.found = found;
        let mine = self.keeps(g.saved.selected.clone(), restricted, &reserved);
        self.keep_wifi(g, &records, &taken, &mine).await;
    }

    /// Whose remembered Wi-Fi phones this instance connects again (spec 5): the one it is pinned to and no other;
    /// else, when another instance neither holds its lease nor has it reserved, the one `selected`, and any other
    /// when the instance isn't `restricted` (the default instance beside named ones)
    fn keeps<'a>(
        &'a self,
        selected: Option<String>,
        restricted: bool,
        reserved: &'a (dyn Fn(&DeviceId) -> bool + Sync),
    ) -> impl Fn(&DeviceId) -> bool + Sync + 'a {
        let pinned = self.cfg.device.as_deref().map(|p| DeviceId::parse(p.trim()));
        let selected = selected.and_then(|s| DeviceId::parse(s.trim()));
        move |id: &DeviceId| {
            if let Some(pinned) = &pinned {
                return pinned.as_ref() == Some(id);
            }
            let elsewhere = || {
                lease::holder(&self.cfg.devices_dir(), id)
                    .and_then(|h| h.instance_name().map(str::to_owned))
                    .is_some_and(|n| n != self.cfg.instance_name())
            };
            (selected.as_ref() == Some(id) || !restricted) && !reserved(id) && !elsewhere()
        }
    }

    /// Controls `id` (found), its lease taken if this instance doesn't hold it yet. `automatic` (nothing pinned or
    /// selected): when another instance holds it, the other devices found are tried in turn
    pub(crate) async fn control(&self, g: &mut Inner, found: &Found, id: DeviceId, automatic: bool) {
        if !g.lease.as_ref().is_some_and(|l| l.is_for(&id)) {
            // the device of before is gone, or isn't the one to control: its lease goes first
            self.let_go(g);
            let others: Vec<DeviceId> =
                found.devices.iter().map(|d| d.id.clone()).filter(|d| automatic && d != &id).collect();
            let order: Vec<DeviceId> = std::iter::once(id).chain(others).collect();
            let (mut elsewhere, mut not_now) = (None, false);
            for candidate in order {
                match self.claim(&candidate, self.holder(&found.info(&candidate))).await {
                    Ok(Claim::Got(lease)) => {
                        tracing::info!("took the lease of {candidate}");
                        g.lease = Some(lease);
                        break;
                    }
                    Ok(Claim::Held(Some(h))) if h.instance_name().is_some_and(|n| n != self.cfg.instance_name()) => {
                        elsewhere = elsewhere.or_else(|| h.instance_name().map(str::to_owned));
                    }
                    // a probe holding it for an instant, this instance's own hint, or a holder that doesn't say who
                    // it is: next round
                    Ok(Claim::Held(_)) => not_now = true,
                    Err(e) => {
                        tracing::warn!("taking the lease of {candidate} failed: {e}");
                        not_now = true;
                    }
                }
            }
            if g.lease.is_none() {
                (g.state, g.state_reason) = match (elsewhere, automatic) {
                    // the one pinned or selected is someone else's: said so
                    (Some(by), false) => (DeviceState::ClaimedElsewhere { by }, None),
                    // automatic, every device someone else's: none here
                    (Some(by), true) if !not_now => {
                        (DeviceState::Absent, Some(DeviceState::ClaimedElsewhere { by }.describe()))
                    }
                    // tried again next round
                    _ => (DeviceState::Absent, None),
                };
                return;
            }
        }
        let Some(device) = g.lease.as_ref().and_then(|lease| lease_device(found, lease)) else { return };
        let props = found.props.get(&device.id).cloned().unwrap_or_default();
        let info = devices::device_info(&device.id, &props);
        if let Some(lease) = &mut g.lease
            && let Err(e) = lease.describe(self.holder(&info))
        {
            tracing::debug!("describing the lease of {} failed: {e}", device.id);
        }
        // the agent stays on its connection while that is listed (a cable plugged in or pulled out moves reads alone);
        // else Wi-Fi when it was turned on, else the cable
        let record = self.wifi.get(&device.id);
        let kept = g.current.as_ref().filter(|c| c.id == device.id).map(|c| (c.serial.clone(), c.transport_id));
        let endpoint = devices::agent_endpoint(device, record.as_ref(), kept.as_ref().map(|(s, t)| (s.as_str(), *t)));
        // another device, or the agent's connection gone (port, address, adb transport): whatever was known of the
        // agent was another's, or is gone with the connection. The agent is started from here on (`WdaStarting` until
        // it is ready)
        let same =
            kept.is_some_and(|(serial, transport)| serial == endpoint.serial && transport == endpoint.transport_id);
        if !same || !matches!(g.state, DeviceState::WdaStarting { .. } | DeviceState::Ready) {
            g.state = DeviceState::WdaStarting { last_error: None };
            g.agent.reset();
        }
        let next = Current {
            id: device.id.clone(),
            serial: endpoint.serial.clone(),
            transport_id: endpoint.transport_id,
            read: devices::read_endpoint(device).map(|e| (e.serial.clone(), e.transport_id)),
            info,
            props,
        };
        self.set_current(g, Some(next));
        g.route_reads();
        g.state_reason = state::join_reasons(found.warnings.iter().cloned());
    }

    /// How this instance's lease describes it, with the device `info`
    pub(crate) fn holder(&self, info: &DeviceInfo) -> Holder {
        Holder {
            name: info.name.clone(),
            model: info.product_type.clone(),
            android: info.product_version.clone(),
            ..Holder::instance(self.cfg.instance_name())
        }
    }

    /// The lease of `id`, taken if no one holds it ([`lease::try_claim`], which may wait a few milliseconds: on a
    /// blocking thread)
    pub(crate) async fn claim(&self, id: &DeviceId, holder: Holder) -> std::io::Result<Claim> {
        let (dir, id) = (self.cfg.devices_dir(), id.clone());
        tokio::task::spawn_blocking(move || lease::try_claim(&dir, &id, &holder))
            .await
            .map_err(std::io::Error::other)?
    }

    /// No device controlled and no lease held any more
    fn let_go(&self, g: &mut Inner) {
        self.set_current(g, None);
        g.agent.reset();
        if g.lease.take().is_some() {
            tracing::info!("let go of the device lease");
        }
    }

    /// Publishes what the round found, for `Request::Daemon`. A task opened on another device than the one controlled
    /// now ends ([`Tasks::device_is`])
    pub(crate) fn publish(&self, g: &Inner) {
        self.tasks.device_is(g.current.as_ref().map(|c| c.info.udid.as_str()));
        let endpoint_id = self.endpoint_id(g);
        let devices: Vec<DeviceInfo> = g.found.devices.iter().map(|d| g.found.info(&d.id)).collect();
        let links: HashMap<_, _> = g
            .found
            .devices
            .iter()
            .map(|d| (d.id.to_string(), devices::wire_links(d)))
            .filter(|(_, l)| !l.is_empty())
            .collect();
        // the way reads go: the cable while there is one, else the agent's connection
        let link = g.current.as_ref().and_then(|c| match c.read {
            Some(_) => Some(Link::Usb),
            None => g.found.device(&c.id).and_then(|d| {
                let agent = d.endpoints.iter().find(|e| e.serial == c.serial && e.transport_id == c.transport_id)?;
                devices::wire_link(&d.id, agent)
            }),
        });
        let pinned = self.cfg.device.clone().or_else(|| g.saved.selected.clone());
        let display = g.display();
        let route = g.mjpeg_route();
        self.snap.send_modify(|s| {
            s.state = g.state.clone();
            s.state_reason = g.state_reason.clone();
            s.device = g.current.as_ref().map(|c| c.info.clone());
            s.link = link;
            s.links = links;
            s.devices = devices;
            s.pinned = pinned;
            s.endpoint_id = endpoint_id;
            s.display = display;
        });
        // told only when it changes: a stream ends with its route
        self.mjpeg_route.send_if_modified(|r| {
            let changed = *r != route;
            *r = route;
            changed
        });
    }

    /// The device controlled now, by its udid, as last published
    pub(crate) fn controlled_udid(&self) -> Option<String> {
        self.snap.borrow().device.as_ref().map(|d| d.udid.clone())
    }
}

/// At start-up, before any device is unlocked: brings an older version's single flag, or a change a crash cut short,
/// into line with the per-device records ([`ictl_unlock::DisableStore::migrate`]). One that fails is logged and
/// changes nothing: until the files are in line every device counts as disabled ([`ictl_unlock::DeviceFlag::is_disabled`]
/// fails closed), and the next change tries again
fn migrate_unlock_disabled(secrets: &Secrets) {
    match secrets.disabled().migrate() {
        Ok(ictl_unlock::Migration::None) => {}
        Ok(ictl_unlock::Migration::Legacy) => tracing::warn!(
            "{}",
            ictl_l10n::log_tr!(
                "旧版本停用了自动解锁（不知道是哪台设备），现在每台设备都停用，用 unlock-reset 逐台恢复",
                "An older version disabled auto-unlock without saying for which device: it is now disabled for every device; re-enable each with unlock-reset"
            )
        ),
        Ok(ictl_unlock::Migration::Orphan(name)) => tracing::warn!(
            "{}",
            ictl_l10n::log_trf!(
                "上次改停用标记时中断了，保守起见 {} 的自动解锁保持停用",
                "Changing the disabled record was cut short last time: auto-unlock stays disabled for {} to be safe",
                name.as_deref().unwrap_or(ictl_l10n::tr!("所有设备", "every device"))
            )
        ),
        Err(e) => tracing::warn!(
            "{}",
            ictl_l10n::log_trf!(
                "整理自动解锁停用记录失败，所有设备暂时停用自动解锁（修好后重启守护进程或运行 unlock-reset）：{e}",
                "Tidying the auto-unlock disabled records failed, so auto-unlock is off for every device for now (restart the daemon or run unlock-reset once fixed): {e}"
            )
        ),
    }
}

/// The device found that `lease` is for
fn lease_device<'a>(found: &'a Found, lease: &Lease) -> Option<&'a Device> {
    found.devices.iter().find(|d| lease.is_for(&d.id))
}

/// The device's state for people, as [`DeviceState::describe`] says it, with the UiAutomator2 agent where that
/// names WDA: the protocol's state stays `WdaStarting` while the agent starts
pub(crate) fn describe_state(state: &DeviceState) -> String {
    match state {
        DeviceState::WdaStarting { last_error: None } => {
            ictl_l10n::tr!("正在启动 UiAutomator2 代理", "Starting the UiAutomator2 agent").into()
        }
        DeviceState::WdaStarting { last_error: Some(e) } => ictl_l10n::trf!(
            "UiAutomator2 代理启动失败，稍后重试：{e}",
            "The UiAutomator2 agent failed to start, retrying later: {e}"
        ),
        other => other.describe(),
    }
}

#[cfg(test)]
mod tests;
