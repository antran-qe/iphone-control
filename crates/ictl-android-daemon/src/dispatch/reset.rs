//! `unlock-reset`: re-enables auto-unlock for a device whose record says a failure disabled it (the iOS daemon's
//! `Daemon::unlock_reset_now`, `ictl-daemon/src/core/unlock.rs`, its words)

use ictl_android::identity::DeviceId;
use ictl_protocol::{Delivery, FailureStage, Outcome, Request, Response};
use ictl_unlock::Reset;

use crate::core::{Daemon, Inner};
use crate::devices::device_label;

impl Daemon {
    /// `unlock-reset`, for the device named or else the one controlled. A request of its own, not the device lane's:
    /// not queued behind what holds the device, which may be entering a passcode (a reset waiting for it would clear
    /// the record a wrong entry just wrote). It takes the device lock only to see that nothing is, and keeps it while
    /// the files change; the screen isn't touched. `expect`: the caller's [`crate::core::CallCtx::expect_udid`],
    /// checked against the device re-enabled (this path skips the device lane, where it is checked otherwise)
    pub(super) async fn unlock_reset_now(&self, req: &Request, expect: Option<&str>) -> Response {
        let named = match req {
            Request::UnlockResetDevice { udid } => udid.as_deref().map(str::trim).filter(|u| !u.is_empty()),
            _ => None,
        };
        let Ok(mut g) = self.inner.try_lock() else {
            return Response::error(ictl_l10n::tr!(
                "守护进程正在操作这台设备（可能正在输入锁屏密码），没有恢复自动解锁；稍后再运行 unlock-reset",
                "The daemon is busy with the device (it may be entering the passcode), so auto-unlock wasn't re-enabled; run unlock-reset again in a moment"
            ))
            .with_failure(Delivery::NotSent, FailureStage::Preflight);
        };
        let (id, label) = match target(&g, named) {
            Ok(t) => t,
            Err(e) => return Response::error(e).with_failure(Delivery::NotSent, FailureStage::Preflight),
        };
        if let Some(want) = expect.filter(|w| !w.eq_ignore_ascii_case(&id.to_string())) {
            return Response::error(ictl_l10n::trf!(
                "要恢复的是 {id}，和请求要求的设备 {want} 不一致，没有恢复",
                "The device to re-enable is {id}, not {want} as the request expected; nothing was re-enabled"
            ))
            .with_failure(Delivery::NotSent, FailureStage::Preflight);
        }
        // `g` is held across the blocking file work, so nothing starts entering a passcode meanwhile; the work itself
        // runs off the async threads
        let store = g.secrets.disabled();
        let lang = ictl_l10n::lang();
        let udid = id.to_string();
        let result = tokio::task::spawn_blocking(move || {
            ictl_l10n::with_lang(lang, || {
                store
                    .reset(&udid)
                    .map_err(|e| ictl_l10n::trf!("恢复自动解锁失败：{e}", "Re-enabling auto-unlock failed: {e}"))
                    .map(|r| match r {
                        Reset::Cleared => {
                            tracing::info!(
                                "{}",
                                ictl_l10n::log_trf!("已恢复 {udid} 的自动解锁", "Auto-unlock re-enabled for {udid}")
                            );
                            ictl_l10n::trf!("已恢复 {label} 的自动解锁", "Auto-unlock re-enabled for {label}")
                        }
                        Reset::WasEnabled => {
                            ictl_l10n::trf!("{label} 的自动解锁没有停用", "Auto-unlock wasn't disabled for {label}")
                        }
                    })
            })
        })
        .await;
        // the lock screen is looked at again at the next call, whatever the record said
        g.unlock.passcode_at = None;
        drop(g);
        match result {
            Ok(Ok(text)) => Response::text_with(text, Outcome::default()),
            Ok(Err(e)) => Response::error(e),
            Err(e) => Response::error(e.to_string()),
        }
    }
}

/// The device to re-enable and its name for people: `named` (any id, connected or not), else the one controlled
fn target(g: &Inner, named: Option<&str>) -> Result<(DeviceId, String), String> {
    let current = g.current.as_ref();
    let id = match named {
        Some(text) => DeviceId::parse(text),
        None => current.map(|c| c.id.clone()),
    };
    let Some(id) = id else {
        return Err(ictl_l10n::tr!(
            "没在控制哪台设备：用 --device 指定要恢复哪台",
            "no device controlled; pass --device"
        )
        .into());
    };
    let label = match current {
        Some(c) if c.id == id => device_label(&c.info),
        _ if g.found.device(&id).is_some() => device_label(&g.found.info(&id)),
        _ => id.to_string(),
    };
    Ok((id, label))
}
