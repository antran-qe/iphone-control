//! How a request goes, in the iOS daemon's order (`ictl-daemon/src/core/dispatch.rs` `Daemon::handle`): the snapshot
//! at once; requests Android has no counterpart for refused; the arguments checked; the tasks' own requests; the
//! task's admission and scope; the device lock; then, holding it, the task's admission again, the expected device and
//! connection, the time in the queue, and the tool, with what is remembered of the screen kept or dropped around an
//! action.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use ictl_android::ops;
use ictl_behavior::Failure;
use ictl_behavior::run::TapTarget;
use ictl_protocol::{
    Data, Delivery, DeviceState, FailureStage, MAX_SCROLL_ROWS, MAX_SEARCH_SCROLLS, MAX_SEQUENCE_POINTS, MAX_TAP_COUNT,
    Outcome, Request, Response, ResponseDevice,
};
use tokio::sync::{Mutex, MutexGuard, oneshot};

use crate::core::{CallCtx, Daemon, Inner, MAX_GESTURE_SECONDS, MAX_WAIT_MS, STALE, describe_state};
use crate::scope::Gated;
use crate::tools::gesture::{self, Stroke};
use crate::tools::{self, alert, apps, keys, logs, observe, text};
use crate::unlock::with_unlock_note;

/// The caller's going away ([`CallCtx::gone`])
pub(crate) type Gone = Option<oneshot::Receiver<()>>;

impl Daemon {
    /// Answers one request. `queued_at`: when it arrived, to drop an action that waited too long
    pub async fn handle(self: &Arc<Self>, req: Request, queued_at: Instant, mut ctx: CallCtx) -> Response {
        // never waits for the device
        if matches!(req, Request::Daemon) {
            return Response::text(serde_json::to_string_pretty(&self.snapshot()).unwrap_or_default());
        }
        if let Some(op) = not_on_android(&req) {
            return Response::error(ictl_l10n::trf!(
                "安卓设备不支持这个操作（{op}）",
                "Not available on Android ({op})"
            ))
            .with_failure(Delivery::NotSent, FailureStage::Preflight);
        }
        if let Err(e) = check_request(&req) {
            return Response::error(e).with_failure(Delivery::NotSent, FailureStage::Preflight);
        }
        // the connection the request arrived on: an action isn't carried out on the next one
        let received = self.attachment.load(Ordering::SeqCst);
        // a task's actions and looks stay on the connection they arrived on
        if ctx.task.is_some() && (req.is_device_action() || ictl_tasks::observes(&req)) && ctx.expect_endpoint.is_none()
        {
            ctx.expect_endpoint = Some(self.endpoint_of(received));
        }
        if let Some(r) = self.tasks.handle(&req, ctx.task.as_deref(), ctx.peer, &mut ctx.gone).await {
            return r;
        }
        // while a task runs, only it acts on the device (or the user, after taking over): see `ictl_tasks`
        let (admission, waited) =
            match self.tasks.admit(&req, ctx.task.as_deref(), &mut ctx.expect_udid, &mut ctx.gone).await {
                Ok(a) => a,
                Err(r) => return r.with_failure(Delivery::NotSent, FailureStage::Preflight),
            };
        if matches!(req, Request::TaskOpen { .. } | Request::TaskEvents { .. }) {
            return Response::error(ictl_l10n::tr!(
                "task_open、task_events 是流式请求，要用 open_task / task_events 打开",
                "task_open and task_events are streaming requests: open them with open_task / task_events"
            ));
        }
        // a scoped task's actions are checked against its apps; a destructive one always asks the user
        let mut gated = Gated::default();
        if let ictl_tasks::Admission::Actor(t) = &admission {
            match self.scope_gate(t, &req, ctx.task_step, ctx.expect_endpoint.as_deref(), &mut ctx.gone).await {
                Ok(g) => gated = g,
                Err(r) => return r.with_failure(Delivery::NotSent, FailureStage::Preflight),
            }
        }
        // held while the task was paused or waiting for the user: the time in the queue starts now
        let queued_at = if waited || gated.asked { Instant::now() } else { queued_at };
        // an action of the task that no announced step covers is a step of its own
        let auto = match &admission {
            ictl_tasks::Admission::Actor(t) if ctx.task_step.is_none() && req.is_device_action() => {
                Some((t.clone(), self.tasks.auto_step(t, &req)))
            }
            _ => None,
        };
        let t0 = Instant::now();
        // boxed: a connection's task shouldn't carry the request's state machine on its stack
        let resp =
            Box::pin(self.handle_admitted(req, queued_at, received, ctx, &admission, gated.unknown_approved)).await;
        if let Some((t, step)) = auto {
            self.tasks.auto_step_done(&t, step, &resp, t0.elapsed().as_millis() as u64);
        }
        resp
    }

    /// [`Self::handle`] once the tasks let the request through: the device lock, the checks under it, the tool
    async fn handle_admitted(
        self: &Arc<Self>,
        req: Request,
        mut queued_at: Instant,
        received: u64,
        mut ctx: CallCtx,
        admission: &ictl_tasks::Admission,
        unknown_approved: bool,
    ) -> Response {
        if matches!(req, Request::InstallApp { .. } | Request::UninstallApp { .. }) {
            return Box::pin(self.handle_apart(req, queued_at, received, ctx, admission)).await;
        }
        // with the device lock, but not a request on the connection it arrived on: it changes the connection
        if matches!(req, Request::SelectDevice { .. }) {
            return Box::pin(self.select_admitted(&req, queued_at, ctx, admission)).await;
        }
        // a check the page repeats anyway: only while nothing else wants the device
        let background = ctx.background
            && matches!(
                req,
                Request::Status
                    | Request::AlertCheck
                    | Request::ListApps { .. }
                    | Request::ListElements { keep_locked: true, .. }
            );
        let mut g = if background {
            if self.acted_within(quiet_before(&req)) {
                return gave_way();
            }
            match self.inner.try_lock() {
                Ok(g) if self.waiting.load(Ordering::SeqCst) == 0 => g,
                _ => return gave_way(),
            }
        } else {
            // still let through now that it holds the lock: the task may have been paused or taken over meanwhile
            match self.lock_admitted(&self.inner, &req, admission, &mut queued_at, &mut ctx.gone, true).await {
                Ok(g) => g,
                Err(r) => return r.with_failure(Delivery::NotSent, FailureStage::Preflight),
            }
        };
        let g = &mut *g;
        if let Err(r) = admit(&req, queued_at, &ctx, g.current.as_ref().map(|c| c.info.udid.as_str())) {
            return r.with_failure(Delivery::NotSent, FailureStage::Preflight);
        }
        if let Err(r) = self.check_attachment(&req, g, received, ctx.expect_endpoint.as_deref()) {
            return r;
        }
        let observation = ictl_tasks::observes(&req).then(|| self.attachment.load(Ordering::SeqCst));
        if let Err(r) = self.scope_recheck(g, &req, admission, unknown_approved).await {
            return r.with_failure(Delivery::NotSent, FailureStage::Preflight);
        }
        // the elements read are out of date once the screen may have changed; only a tap by name whose caller says
        // the layout stays (max_age_ms > 0) keeps them
        let keeps_cache = matches!(req, Request::TapElement { max_age_ms, .. } if max_age_ms > 0);
        let invalidates = req.is_device_action() && !keeps_cache;
        // the display a coordinate was measured on, and whether someone watches the screen
        let (view, watched) = (ctx.expect_view.clone(), ctx.watched);
        // a loop that waits or scrolls stops once the caller goes away, or the task may no longer act
        let mut caller_cancelled = false;
        let mut may_continue = |req: &Request| {
            if caller_cancelled {
                return false;
            }
            if ctx.gone.as_mut().is_some_and(|rx| rx.try_recv().is_ok()) {
                caller_cancelled = true;
                ctx.gone = None;
                return false;
            }
            matches!(self.tasks.still(admission, req), ictl_tasks::Still::Admitted)
        };
        let response = if background {
            // an action that comes meanwhile gets the device at once: the check is read-only, dropping it is safe
            let action = self.give_way.notified();
            tokio::pin!(action);
            action.as_mut().enable();
            if self.waiting.load(Ordering::SeqCst) > 0 {
                gave_way()
            } else {
                let check = Box::pin(self.dispatch(g, req, view.as_deref(), watched, &mut may_continue));
                tokio::select! {
                    r = check => r.with_device(response_device(g)),
                    () = action => gave_way(),
                }
            }
        } else {
            let acted = req.is_device_action();
            if acted {
                // what was read before this action is the screen "before"; what an earlier swipe read, or a picture,
                // is no starting point after it
                g.cache.before_action = g.cache.seen.take_fresh();
                g.cache.repeats.start(&req);
                g.cache.swiped_tree = None;
                g.cache.screenshot = None;
            }
            let r = Box::pin(self.dispatch(g, req, view.as_deref(), watched, &mut may_continue))
                .await
                .with_device(response_device(g));
            if acted {
                g.cache.seen = Default::default();
                g.cache.screenshot = None;
                self.record_action();
            }
            r
        };
        if invalidates {
            g.cache.elements = None;
        }
        // the task looked at the screen of this connection: it may act again
        if observation.is_some_and(|at| at == self.attachment.load(Ordering::SeqCst))
            && g.current.is_some()
            && !matches!(response, Response::Error { .. })
            && let ictl_tasks::Admission::Actor(t) = admission
        {
            t.observed();
        }
        self.publish(g);
        response
    }

    /// The tool for `req`, with the device lock held. `view`: the display a coordinate was measured on
    /// ([`CallCtx::expect_view`]); `watched`: someone watches the screen; `may_continue`: whether a loop that waits or
    /// scrolls may go on
    async fn dispatch(
        &self,
        g: &mut Inner,
        req: Request,
        view: Option<&str>,
        watched: bool,
        may_continue: &mut (dyn FnMut(&Request) -> bool + Send),
    ) -> Response {
        // what the text reports, for clients that act on it (`Response::Text.outcome`)
        let mut outcome = Outcome::default();
        // the same facts as the text, for programs (`Response::Text.data`)
        let mut data = None;
        g.unlock.took = None;
        let r = match req {
            Request::Status => {
                let (text, status) = tools::status(g).await;
                data = Some(Data::Status(status));
                Ok(text)
            }
            Request::Screenshot { region, max_age_ms } => {
                let r = tools::screenshot(g, region, Duration::from_millis(max_age_ms))
                    .await
                    .unwrap_or_else(failure_response);
                return with_unlock_note(r, g.unlock.took.take());
            }
            Request::ListElements { filter, limit, max_age_ms, keep_locked } => {
                observe::list_elements(g, &filter, limit, Duration::from_millis(max_age_ms), keep_locked).await.map(
                    |(text, elements)| {
                        data = Some(elements);
                        text
                    },
                )
            }
            Request::ScrollCollect(ref scan) => {
                observe::scroll_collect(g, scan, || may_continue(&req)).await.map(|(text, collection)| {
                    data = Some(collection);
                    text
                })
            }
            Request::Settle { max_ms } => observe::settle(g, Duration::from_millis(max_ms)).await,
            Request::AlertCheck => alert::alert_check(g).await.map(|(text, alert)| {
                data = Some(Data::Alert { text: alert });
                text
            }),
            Request::WaitFor { ref text, timeout_ms, ref selector } => {
                let timeout = Duration::from_millis(timeout_ms);
                observe::wait_for(g, text, selector, timeout, false, &mut || may_continue(&req)).await
            }
            Request::WaitForDisappearance { ref text, timeout_ms, ref selector } => {
                let timeout = Duration::from_millis(timeout_ms);
                observe::wait_for(g, text, selector, timeout, true, &mut || may_continue(&req)).await
            }
            Request::Tap { x, y, count } => gesture::tap(g, x, y, count, view).await,
            Request::TapSequence { ref points } => gesture::tap_sequence(g, points).await,
            Request::TapElement { ref text, index, max_age_ms, scroll, ref selector } => {
                let target = TapTarget { text, index, max_age: Duration::from_millis(max_age_ms), scroll, selector };
                gesture::tap_element(g, target, &mut || may_continue(&req)).await.map(|(t, missed)| {
                    outcome.tapped_nothing = missed;
                    // nothing was tapped: there is no "before the action" to compare the screen with, or the next
                    // settle would say the tap may not have taken effect
                    if missed {
                        g.cache.before_action = None;
                    }
                    t
                })
            }
            Request::LongPress { x, y, seconds } => gesture::long_press(g, x, y, seconds, view).await,
            Request::Swipe { from, to, seconds, hold } => {
                gesture::swipe(g, Stroke { from, to, seconds, hold }, view, watched).await
            }
            Request::TypeText { ref text, submit } => {
                text::type_text(g, text, submit, &mut outcome.field_verified).await
            }
            Request::ReplaceText { ref text, submit } => {
                text::replace_text(g, text, submit).await.map(|(t, delivery, verified)| {
                    outcome.delivery = Some(delivery);
                    // a password field is written without being read back (ruling R22)
                    outcome.field_verified = Some(verified);
                    t
                })
            }
            Request::PressButton { ref button } => keys::press_button(g, button, watched).await.map(|(t, alert)| {
                outcome.alert_reported = alert;
                t
            }),
            Request::ListApps { include_system } => apps::list_apps(g, include_system).await.map(|(t, apps)| {
                data = Some(apps);
                t
            }),
            Request::LaunchApp { ref app } => apps::launch_app(g, app).await.map(|(t, alert)| {
                outcome.alert_reported = alert;
                t
            }),
            Request::TerminateApp { ref app } => apps::terminate_app(g, app).await,
            Request::OpenUrl { ref url } => apps::open_url(g, url).await.map(|(t, alert)| {
                outcome.alert_reported = alert;
                t
            }),
            Request::ListDevices { links } => {
                let (t, devices) = self.list_devices_text(g, links);
                data = devices;
                Ok(t)
            }
            // through adb: the agent isn't needed
            Request::AppLogs { ref process, ref grep, since_secs, limit, errors_only } => match self.remote(g) {
                Ok((remote, _)) => {
                    let since = Duration::from_secs(since_secs);
                    logs::app_logs(&remote, process, grep, since, limit, errors_only).await
                }
                Err(f) => Err(f),
            },
            Request::CrashReports { ref filter, ref name } => match self.remote(g) {
                Ok((remote, _)) => logs::crash_reports(&remote, filter, name).await,
                Err(f) => Err(f),
            },
            // answered before the device lock is held here: the snapshot, the tasks' requests, what Android has no
            // counterpart for ([`not_on_android`]), install and uninstall ([`Self::handle_apart`]), the selection
            // ([`Daemon::select_admitted`]). Every request is listed, so a new one is given its place
            Request::Daemon
            | Request::InstallApp { .. }
            | Request::UninstallApp { .. }
            | Request::SelectDevice { .. }
            | Request::TaskOpen { .. }
            | Request::TaskEvents { .. }
            | Request::TaskList
            | Request::TaskControl { .. }
            | Request::TaskAgent
            | Request::TaskCheck
            | Request::TaskStep { .. }
            | Request::TaskStepDone { .. }
            | Request::TaskConfirm { .. }
            | Request::TaskNote { .. }
            | Request::TaskFinish { .. }
            | Request::Resign { .. }
            | Request::SetupStep { .. }
            | Request::PinCurrent { .. }
            | Request::WdaForward { .. }
            | Request::MjpegStream
            | Request::ScreenStream
            | Request::WebTargets
            | Request::WebEval { .. }
            | Request::Wifi { .. }
            | Request::WifiList
            | Request::UnlockReset
            | Request::UnlockResetDevice { .. }
            | Request::Touch { .. }
            | Request::Doctor => {
                Err(Failure::msg(ictl_l10n::tr!("这个请求不在这里处理", "This request isn't answered here")))
            }
        };
        let r = r.map_or_else(failure_response, |t| Response::text_data(t, outcome, data));
        with_unlock_note(r, g.unlock.took.take())
    }

    /// Install and uninstall, whose work doesn't hold the device lock (the iOS daemon's `Lane::Install` and
    /// `Lane::Apart`): the lock for the checks made under it and what is looked up (the package to uninstall), let go;
    /// the task's admission checked again, as the look-up took time; then the work, on the connection checked
    async fn handle_apart(
        self: &Arc<Self>,
        req: Request,
        mut queued_at: Instant,
        received: u64,
        mut ctx: CallCtx,
        admission: &ictl_tasks::Admission,
    ) -> Response {
        if let Request::InstallApp { path } = &req
            && let Some(e) = apps::missing_apk(path)
        {
            return Response::error(e).with_failure(Delivery::NotSent, FailureStage::Preflight);
        }
        let (remote, conn, package, device, work) = loop {
            let mut g =
                match self.lock_admitted(&self.inner, &req, admission, &mut queued_at, &mut ctx.gone, true).await {
                    Ok(g) => g,
                    Err(r) => return r.with_failure(Delivery::NotSent, FailureStage::Preflight),
                };
            if let Err(r) = admit(&req, queued_at, &ctx, g.current.as_ref().map(|c| c.info.udid.as_str())) {
                return r.with_failure(Delivery::NotSent, FailureStage::Preflight);
            }
            if let Err(r) = self.check_attachment(&req, &g, received, ctx.expect_endpoint.as_deref()) {
                return r;
            }
            let (remote, conn) = match self.remote(&g) {
                Ok(r) => r,
                Err(f) => return failure_response(f),
            };
            let package = match &req {
                Request::UninstallApp { app } => match apps::uninstall_target(&mut g, &remote, app).await {
                    Ok(p) => Some(p),
                    Err(f) => return failure_response(f),
                },
                _ => None,
            };
            let device = response_device(&g);
            // counted before the device lock goes: a switch that takes it next sees the work under way
            let work = self.apart.start(matches!(req, Request::InstallApp { .. }));
            drop(g);
            match self.preflight_task_check(&req, admission, &mut ctx.gone) {
                TaskCheck::Admitted => break (remote, conn, package, device, work),
                TaskCheck::Refused(r) => return r,
                TaskCheck::Retry => {}
                TaskCheck::Wait(t) => {
                    if let Err(r) = t.wait_running(&mut ctx.gone).await {
                        return r.with_failure(Delivery::NotSent, FailureStage::Preflight);
                    }
                    queued_at = Instant::now();
                }
            }
        };
        let mut outcome = Outcome::default();
        let r = match (&req, package) {
            (Request::InstallApp { path }, _) => self.install_app(remote, conn, path, work).await.map(|(t, alert)| {
                outcome.alert_reported = alert;
                t
            }),
            (_, Some(package)) => {
                let r = self.uninstall_app(remote, conn, &package).await;
                drop(work);
                r
            }
            _ => unreachable!("an uninstall has its package"),
        };
        self.record_action();
        r.map_or_else(failure_response, |t| Response::text_data(t, outcome, None)).with_device(device)
    }

    /// A request on another connection to the device than the one its caller saw (`endpoint`), or an action that
    /// arrived before the connection changed (`received`), isn't carried out: the screen it was meant for is gone
    fn check_attachment(
        &self,
        req: &Request,
        g: &Inner,
        received: u64,
        endpoint: Option<&str>,
    ) -> Result<(), Response> {
        self.check_endpoint(g, endpoint)
            .map_err(|m| Response::error(m).with_failure(Delivery::NotSent, FailureStage::Preflight))?;
        if req.is_device_action() && received != self.attachment.load(Ordering::SeqCst) {
            return Err(Response::error(connection_changed()).with_failure(Delivery::NotSent, FailureStage::Preflight));
        }
        Ok(())
    }

    /// `endpoint` (when the caller named one) is the connection to the device now
    pub(crate) fn check_endpoint(&self, g: &Inner, endpoint: Option<&str>) -> Result<(), &'static str> {
        if endpoint.is_some_and(|e| self.endpoint_id(g).as_deref() != Some(e)) {
            return Err(connection_changed());
        }
        Ok(())
    }

    /// Whether an action on the device ended within `d`
    fn acted_within(&self, d: Duration) -> bool {
        self.last_action.lock().unwrap_or_else(|p| p.into_inner()).is_some_and(|t| t.elapsed() < d)
    }

    fn record_action(&self) {
        *self.last_action.lock().unwrap_or_else(|p| p.into_inner()) = Some(Instant::now());
    }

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

/// Takes `lock`, unless the caller goes away first ([`CallCtx::gone`])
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

fn connection_changed() -> &'static str {
    ictl_l10n::tr!("设备连接已变化，请重新查看屏幕", "The connection changed; observe the screen again")
}

/// How long after an action a background check waits (the iOS daemon's `quiet_before`)
fn quiet_before(req: &Request) -> Duration {
    match req {
        Request::AlertCheck | Request::ListElements { .. } => Duration::from_secs(4),
        _ => Duration::from_secs(1),
    }
}

/// A background check that didn't run, or stopped: an action wanted the device ([`Data::Busy`])
fn gave_way() -> Response {
    Response::text_data(
        ictl_l10n::tr!(
            "手机正在执行操作，这次没查，稍后再查",
            "The phone is busy with an action; not checked this time"
        ),
        Outcome::default(),
        Some(Data::Busy),
    )
}

fn response_device(g: &Inner) -> Option<ResponseDevice> {
    g.current.as_ref().map(|c| ResponseDevice { udid: c.info.udid.clone(), name: c.info.name.clone() })
}

/// A device call that failed, as the answer: with its delivery when it was an input
pub(crate) fn failure_response(f: Failure) -> Response {
    match f.action {
        Some(a) => Response::error(f.message).with_failure(a.delivery, a.stage),
        None => Response::error(f.message),
    }
}

/// Why nothing can be done on the device: its agent doesn't run (yet, or any more)
pub(crate) fn agent_unavailable(state: &DeviceState) -> String {
    // still "ready": the agent was let go of between two rounds, the next one starts it again
    let why = if *state == DeviceState::Ready {
        ictl_l10n::tr!("刚掉线", "just dropped").to_owned()
    } else {
        describe_state(state)
    };
    ictl_l10n::trf!(
        "UiAutomator2 代理不可用（{why}），什么都没有做；守护进程会自动启动它，稍后再试",
        "The UiAutomator2 agent is unavailable ({why}); nothing was done. The daemon starts it by itself, try again shortly"
    )
}

/// Checks done once a request holds its lock: the caller's expected device ([`CallCtx::expect_udid`]) and, for
/// actions, how long it queued ([`STALE`]). The iOS daemon's `admit`, its words
pub(crate) fn admit(
    req: &Request,
    queued_at: Instant,
    ctx: &CallCtx,
    controlled: Option<&str>,
) -> Result<(), Response> {
    if let Some(want) = &ctx.expect_udid
        && !controlled.is_some_and(|u| u.eq_ignore_ascii_case(want))
    {
        return Err(Response::error(ictl_l10n::trf!(
            "正在控制的设备变了(原来是 {want},现在{}),没有执行;先用 iphone_list_devices 确认",
            "The controlled device changed (it was {want}, now {}); not carried out. Check with iphone_list_devices first",
            controlled.map_or(ictl_l10n::tr!("没有设备", "there is no device").into(), |u| ictl_l10n::trf!(
                "是 {u}",
                "it is {u}"
            ))
        )));
    }
    if req.is_device_action() && queued_at.elapsed() > STALE {
        return Err(Response::error(ictl_l10n::trf!(
            "守护进程正忙,这个操作排队超过 {} 秒,已放弃执行(以免落到已经变化的屏幕上);先截图看看再重试",
            "The daemon is busy and this action waited in the queue for more than {} seconds, so it was dropped (it could have landed on a changed screen); take a screenshot and try again",
            STALE.as_secs()
        )));
    }
    Ok(())
}

/// The operation's name (`op`) when Android has no counterpart for `req`: re-signing and setting up WDA, Wi-Fi
/// pairing, the passcode's unlock records, Web Inspector, the live screen and touch (the viewer works from screenshots
/// on Android, spec 5.13), `doctor` (phase 4)
fn not_on_android(req: &Request) -> Option<String> {
    let ios_only = matches!(
        req,
        Request::Resign { .. }
            | Request::SetupStep { .. }
            | Request::PinCurrent { .. }
            | Request::WdaForward { .. }
            | Request::MjpegStream
            | Request::ScreenStream
            | Request::WebTargets
            | Request::WebEval { .. }
            | Request::Wifi { .. }
            | Request::WifiList
            | Request::UnlockReset
            | Request::UnlockResetDevice { .. }
            | Request::Touch { .. }
            | Request::Doctor
    );
    ios_only.then(|| {
        serde_json::to_value(req).ok().and_then(|v| v.get("op")?.as_str().map(str::to_owned)).unwrap_or_default()
    })
}

/// Whether `req` may come `on_endpoint` (`ictl_protocol::RequestEnvelope::endpoint`): the requests the iOS daemon
/// checks the endpoint of (`ictl-daemon/src/core/dispatch.rs` `checks_endpoint`, its `Lane::Device` but the streams and
/// the unlock resets). Android has one connection per device at a time: the endpoint names it, and a request on
/// another is refused ([`Daemon::check_endpoint`])
pub(crate) fn checks_endpoint(req: &Request) -> bool {
    matches!(
        req,
        Request::Status
            | Request::Screenshot { .. }
            | Request::ListElements { .. }
            | Request::Tap { .. }
            | Request::TapSequence { .. }
            | Request::ScrollCollect(_)
            | Request::TapElement { .. }
            | Request::LongPress { .. }
            | Request::Swipe { .. }
            | Request::TypeText { .. }
            | Request::ReplaceText { .. }
            | Request::PressButton { .. }
            | Request::Touch { .. }
            | Request::ListApps { .. }
            | Request::LaunchApp { .. }
            | Request::TerminateApp { .. }
            | Request::OpenUrl { .. }
            | Request::Settle { .. }
            | Request::AlertCheck
            | Request::WaitFor { .. }
            | Request::WaitForDisappearance { .. }
            | Request::ListDevices { .. }
            | Request::WifiList
            | Request::Wifi { .. }
            | Request::AppLogs { .. }
    )
}

/// The Android keycode of a button `PressButton` names: `home`, `back`, `recents`, `lock`, `volume_up`,
/// `volume_down` (also `volume-up`, `volume-down`, as iOS takes them)
pub(crate) fn button_keycode(name: &str) -> Option<u32> {
    Some(match name {
        "home" => ops::HOME,
        "back" => ops::BACK,
        "recents" => ops::APP_SWITCH,
        "lock" => ops::POWER,
        "volume_up" | "volume-up" => ops::VOLUME_UP,
        "volume_down" | "volume-down" => ops::VOLUME_DOWN,
        _ => return None,
    })
}

/// A button [`button_keycode`] doesn't know
pub(crate) fn bad_button() -> &'static str {
    ictl_l10n::tr!(
        "button 只能是 home / back / recents / volume_up / volume_down / lock",
        "button must be home / back / recents / volume_up / volume_down / lock"
    )
}

/// The arguments, checked without the device: the iOS daemon's limits and words (`ictl-daemon/src/core/dispatch.rs`
/// `check_request`); Android's own buttons
pub(crate) fn check_request(req: &Request) -> Result<(), String> {
    req.check_required_text()?;
    match req {
        Request::ScrollCollect(scan)
            if !(1..=MAX_SEARCH_SCROLLS).contains(&scan.max_scrolls)
                || !(1..=MAX_SCROLL_ROWS).contains(&scan.limit) =>
        {
            return Err(ictl_l10n::tr!("超出滚动或行数上限", "scroll or row limit is out of range").into());
        }
        Request::TapElement { scroll: Some(s), .. } if !(1..=MAX_SEARCH_SCROLLS).contains(&s.max) => {
            return Err(ictl_l10n::trf!(
                "scroll 最多滑 1 到 {} 次",
                "scroll can swipe 1 to {} times",
                MAX_SEARCH_SCROLLS
            ));
        }
        Request::ScrollCollect(scan) if scan.x.is_some_and(|x| !x.is_finite() || x < 0.0) => {
            return Err(ictl_l10n::tr!("x 不能是负数", "x can't be negative").into());
        }
        Request::Settle { max_ms } if *max_ms > MAX_WAIT_MS => {
            return Err(ictl_l10n::trf!("max_ms 不能超过 {MAX_WAIT_MS}", "max_ms can't exceed {MAX_WAIT_MS}"));
        }
        Request::WaitFor { timeout_ms, .. } | Request::WaitForDisappearance { timeout_ms, .. }
            if *timeout_ms > MAX_WAIT_MS =>
        {
            return Err(ictl_l10n::trf!(
                "timeout 不能超过 {} 秒",
                "timeout can't exceed {} seconds",
                MAX_WAIT_MS / 1000
            ));
        }
        Request::Tap { x, y, .. } | Request::LongPress { x, y, .. } if !x.is_finite() || !y.is_finite() => {
            return Err(ictl_l10n::tr!("x、y 要是有效的数", "x and y must be valid numbers").into());
        }
        Request::Swipe { from, to, .. } if ![from.0, from.1, to.0, to.1].iter().all(|v| v.is_finite()) => {
            return Err(
                ictl_l10n::tr!("起点、终点要是有效的数", "the start and end points must be valid numbers").into()
            );
        }
        // checked before the device lock is taken and the element cache dropped: a request that can't run doesn't
        // cost the next one its cached tree
        Request::Tap { count, .. } if !(1..=MAX_TAP_COUNT).contains(count) => {
            return Err(ictl_l10n::trf!(
                "count 要是 1 到 {} 的整数",
                "count must be a whole number from 1 to {}",
                MAX_TAP_COUNT
            ));
        }
        Request::TapSequence { points }
            if points.is_empty()
                || points.len() > MAX_SEQUENCE_POINTS
                || !points.iter().all(|(x, y)| x.is_finite() && y.is_finite()) =>
        {
            return Err(ictl_l10n::trf!(
                "一个手势要点 1 到 {} 个点，坐标要是有效的数",
                "a gesture takes 1 to {} points, with valid numbers",
                MAX_SEQUENCE_POINTS
            ));
        }
        Request::PressButton { button } if button_keycode(button).is_none() => return Err(bad_button().into()),
        Request::AppLogs { since_secs, limit, .. } if *since_secs > 3600 || *limit == 0 || *limit > 1000 => {
            return Err(ictl_l10n::tr!(
                "since 最多 3600 秒,limit 要在 1 到 1000 之间",
                "since can be at most 3600 seconds, and limit must be between 1 and 1000"
            )
            .into());
        }
        _ => {}
    }
    let seconds = match req {
        Request::LongPress { seconds, .. } => *seconds,
        Request::Swipe { seconds, hold, .. } => {
            if !hold.is_finite() || *hold < 0.0 {
                return Err(ictl_l10n::trf!("hold 要是不小于 0 的秒数", "hold must be a number of seconds, 0 or more"));
            }
            // how long the hold and the move take together; seconds is checked below on its own, a negative one
            // can't be made up for by hold
            if seconds.is_finite() && *seconds >= 0.0 && seconds + hold > MAX_GESTURE_SECONDS {
                return Err(ictl_l10n::trf!(
                    "seconds 加 hold 不能超过 {MAX_GESTURE_SECONDS} 秒",
                    "seconds plus hold must be at most {MAX_GESTURE_SECONDS} s"
                ));
            }
            *seconds
        }
        _ => return Ok(()),
    };
    if !seconds.is_finite() || !(0.0..=MAX_GESTURE_SECONDS).contains(&seconds) {
        return Err(ictl_l10n::trf!(
            "seconds 要在 0 到 {MAX_GESTURE_SECONDS} 之间",
            "seconds must be between 0 and {MAX_GESTURE_SECONDS}"
        ));
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests;
