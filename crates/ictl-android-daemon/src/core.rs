//! The daemon's shared state and how a request is answered.
//!
//! [`Daemon`] is shared (`Arc`) by every connection. What concerns the device is behind one async lock (`Inner`):
//! requests that act on it take turns. The snapshot `Request::Daemon` returns is kept apart, so it is answered
//! at once even while a request holds the device.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use ictl_protocol::{DaemonSnapshot, Data, DeviceState, InstanceIdentity, Outcome, Request, Response, StatusData};
use tokio::sync::{Mutex, watch};

use crate::Config;

/// What only one request at a time may use: the device and what is known of it
pub(crate) struct Inner {
    pub(crate) state: DeviceState,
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
}

impl Daemon {
    pub fn new(cfg: Config) -> Arc<Self> {
        let first = DaemonSnapshot {
            version: Some(env!("CARGO_PKG_VERSION").into()),
            pid: Some(std::process::id()),
            state: DeviceState::Absent,
            pinned: cfg.device.clone(),
            pinned_by_env: cfg.device.is_some(),
            ..Default::default()
        };
        Arc::new(Self {
            cfg,
            inner: Mutex::new(Inner { state: DeviceState::Absent }),
            snap: watch::channel(first).0,
            task_opening: AtomicUsize::new(0),
            boot_id: uuid::Uuid::new_v4().to_string(),
        })
    }

    /// Which daemon this is, as `Request::Daemon` reports it
    pub fn identity(&self) -> InstanceIdentity {
        InstanceIdentity {
            name: self.cfg.instance_name().to_owned(),
            id: self.cfg.instance_id.clone(),
            data_dir: self.cfg.data_dir.clone(),
            root: self.cfg.root.clone(),
            registry: self.cfg.registry.clone(),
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
        s
    }

    /// Answers one request
    pub async fn handle(self: &Arc<Self>, req: Request) -> Response {
        match req {
            // never waits for the device
            Request::Daemon => Response::text(serde_json::to_string_pretty(&self.snapshot()).unwrap_or_default()),
            Request::Status => {
                let g = self.inner.lock().await;
                let (text, data) = status(&g);
                Response::text_data(text, Outcome::default(), Some(Data::Status(data)))
            }
            _ => Response::error(ictl_l10n::tr!(
                "安卓守护进程还不支持这个请求",
                "The Android daemon doesn't serve this request yet"
            )),
        }
    }
}

/// The status for people and agents, and the same as data for programs. Without a device: the daemon's line alone
fn status(g: &Inner) -> (String, StatusData) {
    (ictl_l10n::trf!("守护进程: {}", "Daemon: {}", g.state.describe()), StatusData::default())
}
