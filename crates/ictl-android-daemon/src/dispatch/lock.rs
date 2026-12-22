//! The device lock and the task's admission around it: taking the lock unless the caller goes away, checking the
//! task again once it is held, and the count of actions waiting for it

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Instant;

use ictl_protocol::{Delivery, FailureStage, Request, Response};
use tokio::sync::{Mutex, MutexGuard};

use super::Gone;
use crate::core::Daemon;

impl Daemon {
    /// The caller's cancellation and the task's admission, checked again without waiting (safe while holding locks).
    /// Takes `gone` at most once
    pub(crate) fn preflight_task_check(
        &self,
        req: &Request,
        admission: &ictl_tasks::Admission,
        gone: &mut Gone,
    ) -> TaskCheck {
        if gone.as_mut().is_some_and(|rx| rx.try_recv().is_ok()) {
            *gone = None;
            return TaskCheck::Refused(cancelled().with_failure(Delivery::NotSent, FailureStage::Preflight));
        }
        match self.tasks.still(admission, req) {
            ictl_tasks::Still::Admitted => TaskCheck::Admitted,
            ictl_tasks::Still::Refused(r) => {
                TaskCheck::Refused(r.with_failure(Delivery::NotSent, FailureStage::Preflight))
            }
            // answered to the client: the user's messages are taken now (else checked again)
            ictl_tasks::Still::Said(t) => match t.said_refusal(gone) {
                Some(r) => TaskCheck::Refused(r.with_failure(Delivery::NotSent, FailureStage::Preflight)),
                None => TaskCheck::Retry,
            },
            ictl_tasks::Still::Wait(t) => TaskCheck::Wait(t),
        }
    }

    /// A request's lock, once the tasks still let it through ([`ictl_tasks::Tasks::still`]): the user may have paused,
    /// taken over or handed back while it queued. A task's request waits for the task to run again, without the lock.
    /// `counted`: while it waits for the lock it counts in [`Daemon::waiting`] (background checks give way to it)
    pub(crate) async fn lock_admitted<'a, T>(
        &self,
        lock: &'a Mutex<T>,
        req: &Request,
        admission: &ictl_tasks::Admission,
        queued_at: &mut Instant,
        gone: &mut Gone,
        counted: bool,
    ) -> Result<MutexGuard<'a, T>, Response> {
        loop {
            let waiting = counted.then(|| Waiting::new(self));
            let g = acquire(lock, gone).await?;
            drop(waiting);
            match self.preflight_task_check(req, admission, gone) {
                TaskCheck::Admitted => return Ok(g),
                TaskCheck::Refused(r) => return Err(r),
                TaskCheck::Retry => {}
                TaskCheck::Wait(t) => {
                    drop(g);
                    t.wait_running(gone).await?;
                    *queued_at = Instant::now();
                }
            }
        }
    }
}

/// What [`Daemon::preflight_task_check`] found
pub(crate) enum TaskCheck {
    /// Go on, holding the locks
    Admitted,
    /// Not carried out (`NotSent`)
    Refused(Response),
    /// The user's messages were taken elsewhere: let go of the locks and check again
    Retry,
    /// The task is paused, taken over or waiting: let go of the locks, wait for it to run again, check again
    Wait(Arc<ictl_tasks::Task>),
}

/// An action waiting for the device lock, counted in [`Daemon::waiting`] until it has it
pub(crate) struct Waiting<'a>(&'a Daemon);

impl<'a> Waiting<'a> {
    pub(crate) fn new(d: &'a Daemon) -> Self {
        d.waiting.fetch_add(1, Ordering::SeqCst);
        d.give_way.notify_waiters();
        Self(d)
    }
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.0.waiting.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Takes `lock`, unless the caller goes away first ([`crate::core::CallCtx::gone`])
pub(crate) async fn acquire<'a, T>(lock: &'a Mutex<T>, gone: &mut Gone) -> Result<MutexGuard<'a, T>, Response> {
    match gone {
        Some(gone) => tokio::select! {
            biased;
            g = lock.lock() => Ok(g),
            Ok(()) = &mut *gone => Err(cancelled()),
        },
        None => Ok(lock.lock().await),
    }
}

fn cancelled() -> Response {
    Response::error(ictl_l10n::tr!(
        "调用方已取消,请求没有执行",
        "The caller cancelled; the request was not carried out"
    ))
}
