//! A task's apps: the scope it is opened with, and what a scoped task's action touches (the iOS daemon's
//! `scope_gate`, `front_app` and `scope_recheck`, `ictl-daemon/src/core/dispatch.rs`; the rules are `ictl_tasks`').
//!
//! The launcher and SystemUI are in every scoped task's scope, as the iOS home screen (`SpringBoard`) is: getting
//! back from elsewhere, the notification shade and the lock screen are no other app.

use std::sync::Arc;
use std::time::Duration;

use ictl_android::oem;
use ictl_android::ops::AndroidOps;
use ictl_behavior::Surface;
use ictl_protocol::{Request, Response, TaskOpened};
use ictl_tasks::{Admission, Check, Target, Task, scope_check};
use tokio::sync::MutexGuard;

use crate::apps::{self, LIST_PACKAGES};
use crate::core::{Daemon, Inner};
use crate::dispatch::{Gone, Waiting, acquire, agent_unavailable};

/// The notification shade, the lock screen and the bars
pub(crate) const SYSTEM_UI: &str = "com.android.systemui";
/// `pm` is quick; this only stops a frozen device from holding the lock
const PM_TIMEOUT: Duration = Duration::from_secs(10);

/// What [`Daemon::scope_gate`] found: whether the user was asked, and whether what they allowed was an action on a
/// screen whose app is unknown (it doesn't join the scope, so [`Daemon::scope_recheck`] needs to know)
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct Gated {
    pub(crate) asked: bool,
    pub(crate) unknown_approved: bool,
}

impl Daemon {
    /// Opens a task on the device controlled (its connection is the task's lease, see `server.rs`). `apps`: names or
    /// package ids it may act in, resolved ([`Self::task_scope`]); none for no limit. The device lock is held from
    /// the look-up to the registration: the device can't change in between
    pub(crate) async fn open_task(
        &self,
        title: &str,
        owner: &str,
        apps: &[String],
        opener: Option<u32>,
    ) -> Result<(Arc<Task>, TaskOpened), String> {
        let mut g = self.inner.lock().await;
        let apps = self.task_scope(&mut g, apps).await?;
        let udid = g.current.as_ref().map(|c| c.info.udid.clone());
        let (task, token) = self.tasks.open(title, owner, udid.as_deref(), apps, opener).map_err(|e| e.to_string())?;
        tracing::info!(
            "{}",
            ictl_l10n::log_trf!("开始任务 {}（{owner}）：{title}", "Task {} started ({owner}): {title}", task.id())
        );
        let opened = TaskOpened { id: task.id().to_owned(), token };
        Ok((task, opened))
    }

    /// A task's scope from names or package ids: the package ids, each once, then the launchers of the device's
    /// maker and SystemUI. Empty (no limit) when no app is named. `Err` names the app that can't be told
    pub(crate) async fn task_scope(&self, g: &mut Inner, apps: &[String]) -> Result<Vec<String>, String> {
        let apps: Vec<&str> = apps.iter().map(|a| a.trim()).filter(|a| !a.is_empty()).collect();
        if apps.is_empty() {
            return Ok(Vec::new());
        }
        let mut out: Vec<String> = Vec::new();
        let mut add = |p: String| {
            if !out.iter().any(|x| x.eq_ignore_ascii_case(&p)) {
                out.push(p);
            }
        };
        for a in apps {
            add(self.resolve_app(g, a).await?);
        }
        let launchers = g.current.as_ref().map(|c| oem::detect(&c.props).launcher_packages.clone()).unwrap_or_default();
        launchers.into_iter().chain([SYSTEM_UI.to_owned()]).for_each(add);
        Ok(out)
    }

    /// The package `app` names ([`apps::resolve_app`]): a package id as it is; any other name among the packages
    /// installed, read from the device
    pub(crate) async fn resolve_app(&self, g: &mut Inner, app: &str) -> Result<String, String> {
        if apps::looks_like_package(app) {
            return Ok(app.to_owned());
        }
        let why = agent_unavailable(&g.state);
        let dev = g.surface().ok_or(why)?;
        let out = dev.shell(LIST_PACKAGES, PM_TIMEOUT).await.map_err(|e| e.message)?;
        if out.code != 0 {
            return Err(ictl_l10n::trf!(
                "读不到已安装的 App：`{LIST_PACKAGES}` 以 {} 退出",
                "Cannot read the installed apps: `{LIST_PACKAGES}` exited with {}",
                out.code
            ));
        }
        apps::resolve_app(&apps::parse_packages(&out.text()), app)
    }

    /// What an action of a task touches, then [`Task::check_scope`]. A destructive action ([`Check::Always`]) asks
    /// even in a task without a scope; every other check is for scoped tasks alone. The device lock is held only to
    /// look the app up, never while the user decides (they may take over meanwhile)
    pub(crate) async fn scope_gate(
        &self,
        task: &Task,
        req: &Request,
        step: Option<u64>,
        endpoint: Option<&str>,
        gone: &mut Gone,
    ) -> Result<Gated, Response> {
        let Some(check) = scope_check(req) else { return Ok(Gated::default()) };
        let target = match check {
            Check::Always { action, detail } => Target::Always { action, detail },
            _ if !task.scoped() => return Ok(Gated::default()),
            Check::AlwaysWhenScoped { action, detail } => Target::AlwaysWhenScoped { action, detail },
            Check::Url(u) => Target::Url(u),
            // web pages are iOS's alone (refused before here)
            Check::Page => return Ok(Gated::default()),
            Check::Launch(app) => {
                let mut g = self.lock_counted(gone, endpoint).await?;
                Target::Launch(self.resolve_app(&mut g, &app).await.map_err(Response::error)?)
            }
            Check::Foreground => {
                // the lock is let go before the user is asked (below); the action checks again once it holds it
                let mut g = self.lock_counted(gone, endpoint).await?;
                Target::Foreground(self.front_app(&mut g).await?)
            }
        };
        let asked = task.check_scope(&target, step, gone).await?;
        // an unknown screen is never let into the scope: the user allowed this action on it, nothing more
        let unknown_approved = asked && target == Target::Foreground(String::new());
        Ok(Gated { asked, unknown_approved })
    }

    /// The device lock for a short look-up on behalf of an action: background checks give way meanwhile
    async fn lock_counted(&self, gone: &mut Gone, endpoint: Option<&str>) -> Result<MutexGuard<'_, Inner>, Response> {
        let _waiting = Waiting::new(self);
        let g = acquire(&self.inner, gone).await?;
        self.check_endpoint(&g, endpoint).map_err(Response::error)?;
        Ok(g)
    }

    /// The app in front ([`Surface::foreground`]; `""` when the device doesn't say), for a scoped task's check.
    /// `Err`: why it can't be told, and so nothing is done
    async fn front_app(&self, g: &mut Inner) -> Result<String, Response> {
        // can't tell which app is in front: a scoped task doesn't act blind
        let unknown = |why: String| {
            Response::error(ictl_l10n::trf!(
                "看不出前台是哪个 App（{why}）；这个任务限定了 App 范围，所以没有操作。稍后截图再试",
                "Can't tell which app is in front ({why}); this task is limited to some apps, so nothing was done. Take a screenshot and try again shortly"
            ))
        };
        let Some(dev) = g.surface() else {
            return Err(unknown(ictl_l10n::tr!("UiAutomator2 代理不可用", "UiAutomator2 agent unavailable").into()));
        };
        match dev.foreground().await {
            Ok(app) => Ok(app.unwrap_or_default()),
            Err(e) => Err(unknown(e.message)),
        }
    }

    /// A scoped task's action on the app in front, checked again once it holds the device lock: the app may have
    /// changed since [`Self::scope_gate`] looked. Nobody is asked now (that would hold the lock): out of scope by now,
    /// it is refused. `unknown_approved`: the user just allowed this action on a screen whose app wasn't named
    pub(crate) async fn scope_recheck(
        &self,
        g: &mut Inner,
        req: &Request,
        admission: &Admission,
        unknown_approved: bool,
    ) -> Result<(), Response> {
        let Admission::Actor(t) = admission else { return Ok(()) };
        if !t.scoped() || !matches!(scope_check(req), Some(Check::Foreground)) {
            return Ok(());
        }
        let app = self.front_app(g).await?;
        recheck_front(t, &app, unknown_approved)
    }
}

/// [`Daemon::scope_recheck`]'s verdict on the app now in front (`""`: the device didn't name it), the iOS daemon's
fn recheck_front(t: &Task, app: &str, unknown_approved: bool) -> Result<(), Response> {
    if app.is_empty() {
        return if unknown_approved {
            Ok(())
        } else {
            Err(Response::error(ictl_l10n::tr!(
                "看不出前台是哪个 App；这个任务限定了 App 范围，所以这一步没有执行。先截图看看再继续",
                "Can't tell which app is in front; this task is limited to some apps, so this step wasn't done. Take a screenshot before going on"
            )))
        };
    }
    if t.within_scope(&Target::Foreground(app.into())) {
        return Ok(());
    }
    Err(Response::error(&ictl_l10n::trf!(
        "前台 App 刚变成了任务范围以外的 {app}，这一步没有执行。先截图看看再继续",
        "The app in front just became {app}, outside the task's scope; this step wasn't done. Take a screenshot before going on"
    )))
}
