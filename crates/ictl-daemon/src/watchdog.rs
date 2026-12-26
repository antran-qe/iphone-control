//! The last resort when the daemon wedges, plus the self-awareness after it: a watchdog thread that exits a stuck daemon
//! and records why in the run-state file ([`ictl_notify::run_state`], which holds the anti-storm alert throttling).
//!
//! ## Watchdog
//! Everything that finishes work under the device lock (a request, a full supervision round) goes through
//! [`crate::Daemon`]'s `publish`, which beats the heartbeat. A round that finds the lock busy skips without beating,
//! so a stuck lock holder shows up as silence. The check runs on its own thread, so a blocked runtime is caught too.
//! The service manager (systemd `Restart=on-failure`, launchd `KeepAlive`) starts a fresh daemon. The exit can't
//! close a HID session first (the stuck request holds the lock it is behind): the fresh daemon clears what that
//! leaves on the phone ([`crate::hidmark`]).
//!
//! ## Abnormal-exit self-awareness
//! While running, the daemon records its live marker in `run-state.json` (independent of `state.json` and the device
//! lock so the watchdog thread can write it safely even when the device lock is wedged). On a clean shutdown
//! (`SIGTERM`/`SIGINT`), the marker is cleared after [`crate::Daemon::shutdown`] completes. Right before
//! `std::process::exit(1)`, the watchdog records its exit reason and silence duration in the same file. On the next
//! startup the daemon logs an abnormal restart and, outside the 30 minute cooldown, notifies about it.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use ictl_notify::run_state::RunState;

use crate::eventlog::EventLog;

/// Longer than any legitimate hold of the device lock (starting WDA, the slowest thing, is a few minutes)
const STUCK_AFTER: Duration = Duration::from_secs(600);
const CHECK_EVERY: Duration = Duration::from_secs(30);

#[derive(Debug, Clone)]
pub(crate) struct Heartbeat {
    start: Instant,
    /// Seconds after `start` of the last beat
    last: Arc<AtomicU64>,
}

impl Heartbeat {
    pub(crate) fn new() -> Self {
        Self { start: Instant::now(), last: Arc::new(AtomicU64::new(0)) }
    }

    pub(crate) fn beat(&self) {
        self.last.store(self.start.elapsed().as_secs(), Ordering::Relaxed);
    }

    fn silent_for(&self) -> Duration {
        Duration::from_secs(self.start.elapsed().as_secs().saturating_sub(self.last.load(Ordering::Relaxed)))
    }

    /// How long the daemon has been stuck, if it is. `waited`: what a wait of [`CHECK_EVERY`] took. Much longer, and
    /// the computer was asleep, which counts as time on Windows (not on Linux and macOS): silence starts over
    fn stuck_for(&self, waited: Duration) -> Option<Duration> {
        if waited >= CHECK_EVERY * 2 {
            self.beat();
        }
        Some(self.silent_for()).filter(|s| *s >= STUCK_AFTER)
    }
}

pub(crate) fn spawn(heartbeat: Heartbeat, log: EventLog, run_state: Arc<RunState>) {
    let watch = move || {
        loop {
            let before = Instant::now();
            std::thread::sleep(CHECK_EVERY);
            if run_state.is_clean_shutdown() {
                return;
            }
            if let Some(silent) = heartbeat.stuck_for(before.elapsed()) {
                if !run_state.mark_watchdog_exit(silent.as_secs()) {
                    return;
                }
                log.log(&ictl_l10n::log_trf!(
                    "守护进程已 {} 秒没有进展，判定卡死，退出后由服务管理器重启",
                    "No progress for {} s, the daemon is stuck; exiting so the service manager restarts it",
                    silent.as_secs()
                ));
                log.flush();
                std::process::exit(1);
            }
        }
    };
    // Shutdown policy: intentionally detached OS thread. The watchdog exists specifically to detect a wedged
    // Tokio event loop, so it must never be owned or cancelled by the event loop or `BackgroundTasks`.
    if let Err(e) = std::thread::Builder::new().name("watchdog".into()).spawn(watch) {
        tracing::warn!("{}", ictl_l10n::log_trf!("启动卡死检测失败：{e}", "Starting the watchdog failed: {e}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_beat_ends_the_silence() {
        let Some(start) = Instant::now().checked_sub(Duration::from_secs(700)) else { return };
        let hb = Heartbeat { start, last: Arc::new(AtomicU64::new(0)) };
        assert!(hb.silent_for() >= STUCK_AFTER);
        assert!(hb.stuck_for(CHECK_EVERY).is_some());
        hb.clone().beat();
        assert!(hb.silent_for() < Duration::from_secs(2));
    }

    /// A computer that slept longer than the limit wakes with a daemon that isn't stuck
    #[test]
    fn sleep_of_the_computer_is_not_silence() {
        let Some(start) = Instant::now().checked_sub(STUCK_AFTER + Duration::from_secs(5)) else { return };
        let hb = Heartbeat { start, last: Arc::new(AtomicU64::new(0)) };
        assert_eq!(hb.stuck_for(STUCK_AFTER), None);
        assert_eq!(hb.stuck_for(CHECK_EVERY), None, "and has the whole limit again");
    }
}
