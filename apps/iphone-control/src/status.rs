//! `iphone-control status` and `iphone-control notify-test`.

use std::path::Path;
use std::time::Duration;

use anyhow::bail;

use ictl_daemon::Snapshot;
use ictl_daemon::protocol::platform::Platform;

use crate::client::snapshot;

pub(crate) async fn status(socket: &Path) -> anyhow::Result<()> {
    print!("{}", render(snapshot(socket).await?));
    Ok(())
}

/// What `status` prints, the platform the daemon reports (`DaemonSnapshot::platform`) deciding which lines it has
fn render(s: Snapshot) -> String {
    let mut out = String::new();
    macro_rules! say {
        ($($arg:tt)*) => {{
            out.push_str(&format!($($arg)*));
            out.push('\n');
        }};
    }
    let android = s.platform() == Platform::Android;
    say!("{}", ictl_l10n::trf!("状态      {}", "State     {}", s.state_describe()));
    if let Some(d) = &s.device {
        // Android's model is in `product_type`, as an iPhone's is
        say!(
            "{}",
            if android {
                ictl_l10n::trf!(
                    "手机      {} {} Android {}",
                    "Phone     {} {} Android {}",
                    d.udid,
                    d.product_type,
                    d.product_version
                )
            } else {
                ictl_l10n::trf!(
                    "手机      {} {} iOS {}",
                    "Phone     {} {} iOS {}",
                    d.udid,
                    d.product_type,
                    d.product_version
                )
            }
        );
    }
    let current = s.device.as_ref().map(|d| d.udid.as_str());
    if let Some(target) = s.handoff {
        say!("{}", ictl_l10n::trf!("连接      正在换到 {target}", "Link      Switching to {target}"));
    } else if let Some(link) = s.link {
        let links = current.and_then(|udid| s.links.get(udid)).map(Vec::as_slice).unwrap_or_default();
        say!("{}", ictl_l10n::trf!("连接      {}", "Link      {}", ictl_daemon::devices::link_label(link, links)));
    }
    if let Some(issue) = &s.connection_issue {
        say!("{}", ictl_l10n::trf!("连接诊断  {issue}", "Link issue  {issue}"));
    }
    let others: Vec<String> = s
        .devices
        .iter()
        .filter(|d| Some(d.udid.as_str()) != current)
        .map(|d| {
            let label = if android {
                ictl_android_daemon::devices::device_label(d)
            } else {
                ictl_daemon::core::device_label(d)
            };
            match s.elsewhere.get(&d.udid) {
                Some(e) => ictl_l10n::trf!("{label}（{}）", "{label} ({})", e.describe()),
                None => label,
            }
        })
        .collect();
    if !others.is_empty() {
        let others = others.join(ictl_l10n::tr!("、", ", "));
        // pinned by IPHONE_UDID (a named instance always is), or every other device another instance's (or registered
        // to one): select can't switch to any of them
        // nor when the registry can't be read (select refuses every device then)
        let free = !s.no_switch
            && s.devices.iter().any(|d| Some(d.udid.as_str()) != current && !s.elsewhere.contains_key(&d.udid));
        let line = if s.pinned_by_env || !free {
            ictl_l10n::trf!(
                "另外接着  {others}（iphone-control devices 查看）",
                "Also on   {others} (see iphone-control devices)"
            )
        } else {
            ictl_l10n::trf!(
                "另外接着  {others}（iphone-control select 切换）",
                "Also on   {others} (switch with iphone-control select)"
            )
        };
        say!("{line}");
    }
    match (&s.pinned, s.pinned_by_env) {
        (Some(p), true) => {
            say!("{}", ictl_l10n::trf!("选设备    IPHONE_UDID 固定为 {p}", "Device    pinned by IPHONE_UDID to {p}"))
        }
        (Some(p), false) if s.no_switch => say!(
            "{}",
            ictl_l10n::trf!(
                "选设备    选定了 {p}（读不了实例登记，现在不能换设备）",
                "Device    {p} selected (the instance registry can't be read: no switching now)"
            )
        ),
        // beside named instances the default one can't go back to automatic: select auto isn't offered
        (Some(p), false) if s.no_auto => say!(
            "{}",
            ictl_l10n::trf!(
                "选设备    选定了 {p}（有命名实例时，默认实例只控制选定的这台）",
                "Device    {p} selected (beside named instances the default instance controls only the one selected)"
            )
        ),
        (Some(p), false) => say!(
            "{}",
            ictl_l10n::trf!(
                "选设备    选定了 {p}（iphone-control select auto 改回自动选）",
                "Device    {p} selected (iphone-control select auto for automatic)"
            )
        ),
        // beside named instances the default one doesn't choose by itself
        (None, _) if s.no_auto && s.no_switch => say!(
            "{}",
            ictl_l10n::tr!(
                "选设备    没选定（读不了实例登记，现在不能选设备）",
                "Device    none selected (the instance registry can't be read: no selecting now)"
            )
        ),
        (None, _) if s.no_auto => say!(
            "{}",
            ictl_l10n::tr!(
                "选设备    没选定（有命名实例时默认实例不自动选：iphone-control select <UDID> 选定一台）",
                "Device    none selected (beside named instances the default instance doesn't choose one: select one with iphone-control select <UDID>)"
            )
        ),
        (None, _) if !others.is_empty() => say!(
            "{}",
            ictl_l10n::tr!(
                "选设备    自动（正在控制的那台断开才换）",
                "Device    automatic (switches only when the controlled one disconnects)"
            )
        ),
        (None, _) => {}
    }
    let p = &s.persisted;
    if android {
        // an Android phone has no WDA, signing or passcode: the agent is what has to be up
        say!(
            "{}",
            ictl_l10n::trf!(
                "Agent 就绪：{}",
                "Agent ready: {}",
                if matches!(s.state, ictl_daemon::protocol::DeviceState::Ready) {
                    ictl_l10n::tr!("是", "yes")
                } else {
                    ictl_l10n::tr!("否", "no")
                }
            )
        );
    } else if s.native {
        // 原生控制用不到 WDA 和签名：不提示装 WDA（签名详情见 doctor）
        say!(
            "{}",
            ictl_l10n::tr!(
                "控制方式  原生（iOS 27 起不用 WDA；要改回 WDA，在 ~/.config/iphone-control/env 里设 ICTL_IOS_BACKEND=wda）",
                "Control   native (no WDA from iOS 27; to go back to WDA, set ICTL_IOS_BACKEND=wda in ~/.config/iphone-control/env)"
            )
        );
    } else {
        say!("WDA       {}", p.wda_bundle.as_deref().unwrap_or(ictl_l10n::tr!("未签名", "not signed")));
        match &s.device_profile {
            ictl_daemon::core::DeviceProfile::Missing => {
                say!(
                    "{}",
                    ictl_l10n::tr!(
                        "描述文件  这台手机上没有装当前 Apple ID 签的 WDA（iphone-control setup）",
                        "Profile   no WDA signed by the current Apple ID on this phone (iphone-control setup)"
                    )
                )
            }
            dp => {
                if let Some(left) = dp.left(p) {
                    let whose = if matches!(dp, ictl_daemon::core::DeviceProfile::Expires(_)) {
                        ictl_l10n::tr!("手机上的", "on the phone, ")
                    } else {
                        ictl_l10n::tr!("上次签的", "last signed, ")
                    };
                    say!(
                        "{}",
                        ictl_l10n::trf!(
                            "描述文件  {whose}还剩 {} 小时",
                            "Profile   {whose}{} hours left",
                            left.as_secs() / 3600
                        )
                    );
                }
            }
        }
        if let Some(r) = p.last_resign_text() {
            say!("{}", ictl_l10n::trf!("上次重签  {r}", "Re-signed {r}"));
        }
    }
    if !android {
        let unlock = match (s.auto_unlock, s.unlock_disabled) {
            (_, true) => ictl_l10n::tr!(
                "已停用（之前输错过，iphone-control unlock-reset）",
                "disabled (a wrong passcode earlier; iphone-control unlock-reset)"
            ),
            (true, false) => ictl_l10n::tr!("已启用", "enabled"),
            (false, false) => ictl_l10n::tr!("未启用", "off"),
        };
        say!("{}", ictl_l10n::trf!("自动解锁  {unlock}", "Unlock    {unlock}"));
    }
    say!(
        "{}",
        ictl_l10n::trf!(
            "通知      {}",
            "Notify    {}",
            if s.notify_configured {
                ictl_l10n::tr!("已配置", "configured")
            } else {
                ictl_l10n::tr!("未配置", "not configured")
            }
        )
    );
    say!("{}", ictl_l10n::tr!("\n最近日志：", "\nRecent log:"));
    for l in s.log_tail {
        say!("  {l}");
    }
    out
}

/// The Bark group of the alerts of `platform`'s phones
pub(crate) fn group(platform: Platform) -> &'static str {
    match platform {
        Platform::Ios => "iPhone",
        Platform::Android => "Android",
    }
}

/// Every alert's sample on `platform` — (name, title, body) — about `device`, the phone the daemon controls (none:
/// a sample name). The Android ones call a phone by its name as the daemon's alerts do, Android when it has none
fn samples(
    platform: Platform,
    device: Option<&ictl_daemon::protocol::DeviceInfo>,
) -> Vec<(&'static str, String, String)> {
    match platform {
        Platform::Ios => {
            let target =
                device.map_or_else(ictl_daemon::notify::Target::sample, |d| ictl_daemon::notify::Target::of(Some(d)));
            ictl_daemon::notify::Event::samples()
                .iter()
                .map(|e| {
                    let (title, body) = e.title_body(&target);
                    (e.sample_name(), title, body)
                })
                .collect()
        }
        Platform::Android => match device.map(|d| d.name.trim()).filter(|n| !n.is_empty()) {
            Some(name) => ictl_android_daemon::notify::sample_events_for(name),
            None => ictl_android_daemon::notify::sample_events(),
        },
    }
}

pub(crate) async fn notify_test(socket: &Path, data_dir: &Path, only: Option<&str>) -> anyhow::Result<()> {
    let cfg = ictl_daemon::Config::from_env(data_dir).notify;
    let channels = cfg.channels();
    if channels == 0 {
        bail!(
            "{}",
            ictl_l10n::tr!(
                "没有配置通知渠道：运行 iphone-control setup --reconfigure 选「通知」，\
             或在 ~/.config/iphone-control/env 里填 BARK_KEY、或 TG_BOT_TOKEN + TG_CHAT_ID、或 SLACK_WEBHOOK_URL，再重启守护进程",
                "No notification channel configured: run iphone-control setup --reconfigure and pick notifications, or set BARK_KEY, or TG_BOT_TOKEN + TG_CHAT_ID, or SLACK_WEBHOOK_URL, in ~/.config/iphone-control/env and restart the daemon"
            )
        );
    }
    let platform = crate::cli_platform();
    // the device the daemon controls, as a real notification names it; without the daemon, a sample
    let device = match tokio::time::timeout(Duration::from_secs(2), snapshot(socket)).await {
        Ok(Ok(s)) => s.device,
        _ => None,
    };
    let all = samples(platform, device.as_ref());
    let events: Vec<_> = all.iter().filter(|(name, ..)| only.is_none_or(|n| *name == n)).collect();
    if events.is_empty() {
        let names: Vec<&str> = all.iter().map(|(name, ..)| *name).collect();
        bail!("{}", ictl_l10n::trf!("没有这类事件，可选：{}", "No such event; choose from: {}", names.join(" / ")));
    }
    let mut failed = 0;
    for (name, title, body) in events {
        let ok =
            ictl_notify::send(&cfg, group(platform), &ictl_l10n::trf!("[测试] {title}", "[test] {title}"), body).await;
        println!(
            "{}",
            ictl_l10n::trf!(
                "{} {:<14} {title}（{ok}/{channels} 个渠道成功）",
                "{} {:<14} {title} ({ok}/{channels} channels succeeded)",
                if ok == channels { "✅" } else { "❌" },
                name
            )
        );
        failed += usize::from(ok < channels);
        // Bark 同组消息太密会被手机合并，隔一下
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
    if failed > 0 {
        bail!(
            "{}",
            ictl_l10n::trf!(
                "{failed} 条没有全部发出去，详见上面的 WARN 日志",
                "{failed} notification(s) were not sent to every channel, see the WARN log above"
            )
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ictl_l10n::{Lang, with_lang};

    fn snapshot(platform_registry: &str, device: serde_json::Value, state: &str) -> Snapshot {
        serde_json::from_value(serde_json::json!({
            "state": {"state": state},
            "device": device,
            "link": "usb", "links": {}, "endpoint_id": "usb:1",
            "devices": [device],
            "native": false,
            "persisted": {"wda_bundle": "com.example.wda"},
            "auto_unlock": true, "unlock_disabled": false, "notify_configured": true,
            "log_tail": ["started"],
            "instance": {
                "name": "default", "id": "default", "data_dir": "/d", "root": "/d", "registry": platform_registry,
                "socket": "/d/ctl.sock", "boot_id": "b", "selection_generation": 0
            }
        }))
        .unwrap()
    }

    fn render_en(s: Snapshot) -> String {
        with_lang(Lang::En, || render(s))
    }

    /// What an iPhone's status has always said, line for line
    #[test]
    fn ios_status_text_is_unchanged() {
        let phone = serde_json::json!({"udid": "0A1B2C3D4E5F", "name": "", "product_type": "iPhone15,2", "product_version": "26.1"});
        let mut s = snapshot("/c/instances", phone, "ready");
        s.device_profile = ictl_daemon::core::DeviceProfile::Missing;
        let text = render_en(s.clone());
        assert_eq!(
            text,
            "State     Ready\n\
             Phone     0A1B2C3D4E5F iPhone15,2 iOS 26.1\n\
             Link      USB\n\
             WDA       com.example.wda\n\
             Profile   no WDA signed by the current Apple ID on this phone (iphone-control setup)\n\
             Unlock    enabled\n\
             Notify    configured\n\
             \n\
             Recent log:\n  started\n"
        );
        s.native = true;
        s.auto_unlock = false;
        assert_eq!(
            render_en(s),
            "State     Ready\n\
             Phone     0A1B2C3D4E5F iPhone15,2 iOS 26.1\n\
             Link      USB\n\
             Control   native (no WDA from iOS 27; to go back to WDA, set ICTL_IOS_BACKEND=wda in ~/.config/iphone-control/env)\n\
             Unlock    off\n\
             Notify    configured\n\
             \n\
             Recent log:\n  started\n"
        );
        // no registry named: an older daemon, which is iOS
        let phone =
            serde_json::json!({"udid": "A", "name": "", "product_type": "iPhone15,2", "product_version": "26.1"});
        let mut older = snapshot("/c/instances", phone, "ready");
        older.instance = None;
        assert!(render_en(older).contains("Phone     A iPhone15,2 iOS 26.1\n"));
    }

    #[test]
    fn android_status_says_android_and_no_wda() {
        let pixel = serde_json::json!({"udid": "0A1B2C3D4E5F", "name": "Pixel", "product_type": "Pixel 8a", "product_version": "16"});
        let ready = render_en(snapshot("/c/instances-android", pixel.clone(), "ready"));
        assert_eq!(
            ready,
            "State     Ready\n\
             Phone     0A1B2C3D4E5F Pixel 8a Android 16\n\
             Link      USB\n\
             Agent ready: yes\n\
             Notify    configured\n\
             \n\
             Recent log:\n  started\n"
        );
        let starting = render_en(snapshot("/c/instances-android", pixel.clone(), "absent"));
        assert!(starting.contains("Agent ready: no\n") && !starting.contains("Agent ready: yes"), "{starting}");
        for text in [&ready, &starting] {
            for word in ["WDA", "Profile", "Unlock", "iOS", "Re-signed", "native"] {
                assert!(!text.contains(word), "{word}: {text}");
            }
        }
        let zh = with_lang(Lang::Zh, || render(snapshot("/c/instances-android", pixel, "ready")));
        assert!(zh.contains("手机      0A1B2C3D4E5F Pixel 8a Android 16\n") && zh.contains("Agent 就绪：是\n"), "{zh}");
        assert!(!zh.contains("WDA") && !zh.contains("自动解锁") && !zh.contains("描述文件"), "{zh}");
    }

    /// The phones beside the one controlled are described as Android ones
    #[test]
    fn other_android_phones_are_named_as_android() {
        let pixel =
            serde_json::json!({"udid": "A", "name": "Pixel", "product_type": "Pixel 8a", "product_version": "16"});
        let mut s = snapshot("/c/instances-android", pixel, "ready");
        s.devices.push(ictl_daemon::protocol::DeviceInfo {
            udid: "B".into(),
            name: "Tab".into(),
            product_type: "SM-X1".into(),
            product_version: "15".into(),
        });
        let text = render_en(s);
        assert!(text.contains("Tab (SM-X1 Android 15, B)"), "{text}");
        assert!(!text.contains(" iOS "), "{text}");
    }

    /// `notify-test` on an Android machine sends the Android alerts, the controlled phone named in them as the
    /// daemon's own alerts name it, and "Android" without one; an iPhone's are the iOS alerts
    #[test]
    fn notify_test_on_android_uses_android_samples() {
        let keys = ["offline", "online", "unlock", "trust", "agent", "agent-back", "daemon", "task-waiting"];
        let names = |samples: &[(&'static str, String, String)]| samples.iter().map(|(n, _, _)| *n).collect::<Vec<_>>();
        let phone = ictl_daemon::protocol::DeviceInfo {
            udid: "A".into(),
            name: "  Pixel Test ".into(),
            product_type: "Pixel 8a".into(),
            product_version: "16".into(),
        };
        let named = with_lang(Lang::En, || samples(Platform::Android, Some(&phone)));
        assert_eq!(names(&named), keys);
        assert!(named.iter().any(|(_, title, body)| title.contains("Pixel Test") || body.contains("Pixel Test")));
        assert!(named.iter().all(|(_, title, body)| !title.contains(" Pixel Test") && !body.contains("  Pixel")));
        let unnamed = ictl_daemon::protocol::DeviceInfo { name: " ".into(), ..phone };
        for device in [None, Some(&unnamed)] {
            let samples = with_lang(Lang::En, || samples(Platform::Android, device));
            assert_eq!(names(&samples), keys);
            assert!(samples.iter().any(|(_, title, _)| title.contains("Android")), "{samples:?}");
        }
        let ios = with_lang(Lang::En, || samples(Platform::Ios, None));
        assert!(!names(&ios).contains(&"agent"), "{:?}", names(&ios));
        assert_eq!(names(&ios).len(), 10);
        assert_eq!(group(Platform::Android), "Android");
        assert_eq!(group(Platform::Ios), "iPhone");
    }
}
