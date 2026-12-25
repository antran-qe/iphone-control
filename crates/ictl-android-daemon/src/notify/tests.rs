//! The Android daemon's alerts: their words in both languages, what is pushed, flushed and told, and the sends waited
//! for on shutdown. Nothing leaves the process: the configs here have no channel, or one on a port nothing listens on

use std::sync::Arc;
use std::time::Duration;

use ictl_l10n::{Lang, with_lang};

use super::*;
use crate::Daemon;
use crate::dispatch::tests::{closed_slack, config, device, rig};

/// A serial as the docs write one: no alert may carry it
const SERIAL: &str = "0A1B2C3D4E5F";
const SLACK: &str = "https://hooks.slack.com/services/T000/B000/XXXX";

fn words(e: &Event, lang: Lang) -> (String, String) {
    with_lang(lang, || e.title_body("Pixel 8a"))
}

/// What the daemon told so far, (title, body) each
fn told(d: &Daemon) -> Vec<(String, String)> {
    d.told.lock().unwrap().clone()
}

#[test]
fn every_event_has_a_sample_and_a_unique_key() {
    let samples = Event::samples();
    let mut keys: Vec<&str> = samples.iter().map(Event::key).collect();
    keys.sort_unstable();
    keys.dedup();
    // each event has a key of its own (`Uncontrolled` is told under `offline`, in place of `DeviceOffline`): eight
    // unique keys among eight samples is every key once
    assert_eq!(keys.len(), samples.len(), "{keys:?}");
    assert_eq!(samples.len(), 8, "a new event adds its sample");
    assert_eq!(keys, ["agent", "agent-back", "daemon", "offline", "online", "task-waiting", "trust", "unlock"]);
    for e in &samples {
        assert_eq!(e.sample_name(), e.key());
    }
    let names: Vec<&str> = sample_events().into_iter().map(|(name, ..)| name).collect();
    assert_eq!(names, samples.iter().map(Event::sample_name).collect::<Vec<_>>());
}

#[test]
fn words_name_the_device_and_never_a_serial() {
    for lang in [Lang::Zh, Lang::En] {
        for (name, title, body) in with_lang(lang, || sample_events_for("Pixel 8a")) {
            assert!(title.contains("Pixel 8a"), "{name} ({lang:?}): {title}");
            assert!(!body.is_empty(), "{name} ({lang:?})");
            assert!(!title.contains(SERIAL) && !body.contains(SERIAL), "{name} ({lang:?}): {title} / {body}");
        }
        for (name, title, _) in with_lang(lang, sample_events) {
            assert!(title.contains("Android"), "{name} ({lang:?}): no name given, Android: {title}");
        }
    }
}

#[test]
fn offline_says_which_device_the_agent_uses_now() {
    let e = Event::DeviceOffline {
        minutes: 10,
        name: Some("Pixel 8a".into()),
        now_using: Some("ictl-ci".into()),
        wifi: false,
    };
    let (_, body) = e.title_body("x");
    assert!(body.contains("ictl-ci"), "{body}");
    let (title, body) = words(&e, Lang::En);
    assert_eq!(title, "Pixel 8a offline for 10 minutes");
    assert!(body.contains("now controls another device: ictl-ci"), "{body}");
    let (title, body) = words(&e, Lang::Zh);
    assert_eq!(title, "Pixel 8a 已离线 10 分钟");
    assert!(body.contains("ictl-ci"), "{body}");
}

#[test]
fn one_minute_offline_is_singular() {
    let e = Event::DeviceOffline { minutes: 1, name: Some("Pixel".into()), now_using: None, wifi: false };
    assert_eq!(words(&e, Lang::En).0, "Pixel offline for 1 minute");
    assert_eq!(words(&e, Lang::Zh).0, "Pixel 已离线 1 分钟");
}

#[test]
fn offline_wifi_phone_says_to_plug_in_once() {
    let plug_in = "If the phone restarted or changed networks, its Wi-Fi connection (adb tcpip) is gone: plug it in by USB once and the daemon turns Wi-Fi back on.";
    let without = "Can't reach this phone: check the USB cable or wireless debugging, and whether it ran out of battery. The daemon waits for it to come back and recovers automatically once it is reconnected.";
    let gone = |wifi| Event::DeviceOffline { minutes: 10, name: Some("Pixel 8a".into()), now_using: None, wifi };
    let (title, body) = words(&gone(true), Lang::En);
    assert_eq!(title, "Pixel 8a offline for 10 minutes");
    assert!(body.ends_with(plug_in), "{body}");
    assert_eq!(body, format!("{without}\n{plug_in}"));
    assert_eq!(words(&gone(false), Lang::En).1, without, "unchanged without Wi-Fi");
    let (_, body) = words(&gone(true), Lang::Zh);
    assert!(body.ends_with("用 USB 接一次，守护进程会重新打开 Wi-Fi。"), "{body}");
    assert!(!words(&gone(false), Lang::Zh).1.contains("Wi-Fi 连接"));
    // with another device controlled meanwhile, too
    let other = Event::DeviceOffline {
        minutes: 10,
        name: Some("Pixel 8a".into()),
        now_using: Some("ictl-ci".into()),
        wifi: true,
    };
    assert!(words(&other, Lang::En).1.ends_with(plug_in));
    // the sample notify-test sends stays the one without
    assert!(Event::samples().iter().any(|e| matches!(e, Event::DeviceOffline { wifi: false, .. })));
}

#[test]
fn offline_without_another_device_waits_and_with_none_ever_says_so() {
    let waits = Event::DeviceOffline { minutes: 10, name: Some("Pixel 8a".into()), now_using: None, wifi: false };
    let (_, body) = words(&waits, Lang::En);
    assert!(body.contains("waits for it to come back"), "{body}");
    let (_, body) = words(&waits, Lang::Zh);
    assert!(body.contains("等它回来"), "{body}");
    let none = Event::DeviceOffline { minutes: 10, name: None, now_using: None, wifi: false };
    let (title, body) = words(&none, Lang::En);
    assert_eq!(title, "No Android device for 10 minutes");
    assert!(body.contains("No Android device has been found since the daemon started"), "{body}");
    let (title, body) = words(&none, Lang::Zh);
    assert_eq!(title, "10 分钟没有安卓设备");
    assert!(body.contains("守护进程启动以来没有找到安卓设备"), "{body}");
}

#[test]
fn devices_none_controlled_say_the_state_and_what_to_run() {
    let e = Event::Uncontrolled { minutes: 10, state: Some("held by the instance x".into()) };
    let (title, body) = words(&e, Lang::En);
    assert_eq!(title, "No Android device controlled for 10 minutes");
    assert!(body.contains("Android devices were found, but the daemon hasn't controlled any of them"), "{body}");
    assert!(body.contains("\nState: held by the instance x\n"), "{body}");
    assert!(body.contains("iphone-control status") && body.contains("iphone-control select"), "{body}");
    let (title, body) = words(&e, Lang::Zh);
    assert_eq!(title, "10 分钟没有控制安卓设备");
    assert!(body.contains("找到了安卓设备") && body.contains("\n状态：held by the instance x\n"), "{body}");
    assert!(body.contains("iphone-control status") && body.contains("iphone-control select"), "{body}");
    let (_, body) = words(&Event::Uncontrolled { minutes: 10, state: None }, Lang::En);
    assert!(!body.contains("State:"), "{body}");
    assert_eq!(e.key(), "offline", "one time without a device: told once, either way");
}

#[test]
fn online_says_the_daemon_keeps_the_other_device() {
    let back = Event::DeviceOnline { minutes: 12, name: "Pixel 8a".into(), still_using: None };
    assert_eq!(words(&back, Lang::En).0, "Pixel 8a reconnected");
    let keeps = Event::DeviceOnline { minutes: 12, name: "Pixel 8a".into(), still_using: Some("Pixel_9a".into()) };
    let (_, body) = words(&keeps, Lang::En);
    assert!(body.contains("keeps controlling Pixel_9a"), "{body}");
    let (_, body) = words(&keeps, Lang::Zh);
    assert!(body.contains("继续控制 Pixel_9a"), "{body}");
}

#[test]
fn unlock_disabled_says_what_to_do() {
    for lang in [Lang::Zh, Lang::En] {
        let (_, body) = words(&Event::UnlockDisabled, lang);
        assert!(body.contains("iphone-control passcode set"), "{body}");
        assert!(body.contains("iphone-control unlock-reset"), "{body}");
        assert!(body.find("passcode set") < body.find("unlock-reset"), "the PIN checked first: {body}");
    }
    let (title, body) = words(&Event::UnlockDisabled, Lang::En);
    assert_eq!(title, "Pixel 8a: auto-unlock failed and was disabled");
    assert!(body.contains("Unlock the phone by hand"), "{body}");
    assert!(words(&Event::UnlockDisabled, Lang::Zh).1.contains("请手动解锁"));
}

#[test]
fn needs_trust_says_tap_allow_and_the_timeout_setting() {
    let (_, body) = words(&Event::NeedsTrust, Lang::En);
    assert!(body.contains("tap Allow"), "{body}");
    assert!(body.contains("Disable adb authorization timeout") && body.contains("Developer options"), "{body}");
    let (_, body) = words(&Event::NeedsTrust, Lang::Zh);
    assert!(body.contains("允许") && body.contains("停用 adb 授权超时功能") && body.contains("开发者选项"), "{body}");
}

#[test]
fn long_words_are_cut() {
    let why = format!("line one\nline two {}", "x".repeat(500));
    let (_, body) = words(&Event::AgentDown { why }, Lang::En);
    assert!(body.contains("line one line two x") && body.contains('…'), "{body}");
    assert!(!body.contains(&"x".repeat(201)), "cut to 200: {body}");
    let e = Event::TaskWaiting { title: format!("给妈妈\n发消息{}", "很".repeat(200)), action: "a".repeat(100) };
    let (title, body) = words(&e, Lang::Zh);
    assert!(title.starts_with("Pixel 8a"), "{title}");
    assert!(body.contains("「给妈妈 发消息") && body.contains("…」"), "{body}");
    assert!(body.contains(&format!("{}…", "a".repeat(80))) && !body.contains(&"a".repeat(81)), "{body}");
}

/// The agent's error as adb and the start say it quotes the serial ("device '…' not found", "… is another device
/// now (…)"): the alert names the device instead, the other device as another one, any emulator's serial too
#[tokio::test]
async fn agent_down_never_carries_a_serial() {
    // an emulator on emulator-5554
    let r = rig(device()).await;
    let mut g = r.d.inner.lock().await;
    let why = "device 'emulator-5554' not found; emulator-5556 neither; emulator:Pixel_9a";
    (0..3).for_each(|_| g.agent_failed(why, &[]));
    r.d.flush_alerts(&mut g);
    // a phone on wireless debugging: its serial inside the service's name, and another phone's id
    let wireless = format!("adb-{SERIAL}-x1y2z3._adb-tls-connect._tcp");
    let phone = g.current.as_mut().unwrap();
    (phone.id, phone.serial, phone.info.name) = (DeviceId::parse(SERIAL).unwrap(), wireless.clone(), "Pixel 8a".into());
    g.alerts.controlling(&DeviceId::parse(SERIAL).unwrap());
    let why = format!("{wireless} is another device now (9Z8Y7X6W5V4U); device '{SERIAL}' not found");
    (0..3).for_each(|_| g.agent_failed(&why, &["9Z8Y7X6W5V4U".into()]));
    r.d.flush_alerts(&mut g);
    drop(g);
    let told = told(&r.d);
    assert_eq!(told.len(), 2, "{told:?}");
    for (title, body) in &told {
        for serial in [SERIAL, "emulator-5554", "emulator-5556", "emulator:", "9Z8Y7X6W5V4U", "_adb-tls"] {
            assert!(!title.contains(serial) && !body.contains(serial), "{serial}: {title} / {body}");
        }
    }
    assert!(told[0].1.contains("device 'Pixel_9a' not found; Pixel_9a neither; Pixel_9a"), "{:?}", told[0]);
    let another = ictl_l10n::in_own_lang(|| ictl_l10n::tr!("另一台设备", "another device"));
    assert!(told[1].1.contains(&format!("Pixel 8a is another device now ({another}); device 'Pixel 8a' not found")));
}

#[test]
fn unserial_leaves_the_rest() {
    let known = [("emulator-5554", "Pixel_9a")];
    assert_eq!(unserial("emulator- emulator-x emulator-5554x", &known, "d"), "emulator- emulator-x Pixel_9ax");
    assert_eq!(unserial("a emulator-12 b", &[("", "never")], "d"), "a d b");
    assert_eq!(unserial("改不了：emulator-5556。", &known, "设备"), "改不了：设备。");
}

#[test]
fn restarts_count_the_ones_in_the_last_hour() {
    let (title, body) = words(&Event::DaemonRestarted { recent: 1, suppressed: 0 }, Lang::En);
    assert_eq!(title, "Pixel 8a: daemon restarted after an unexpected exit");
    assert!(!body.contains("suppressed") && !body.contains("last hour"), "{body}");
    let (_, body) = words(&Event::DaemonRestarted { recent: 11, suppressed: 9 }, Lang::En);
    assert!(body.contains("9 earlier abnormal restart") && body.contains("11 in the last hour"), "{body}");
    let (_, body) = words(&Event::DaemonRestarted { recent: 3, suppressed: 0 }, Lang::Zh);
    assert!(body.contains("近 1 小时内已异常重启 3 次"), "{body}");
}

#[test]
fn cooldowns_follow_the_watchers() {
    let mut dedup = ictl_notify::Dedup::default();
    let now = std::time::Instant::now();
    let mut sends = |e: &Event, at| dedup.should_send(e.key(), e.cooldown(), at);
    assert!(sends(&Event::NeedsTrust, now));
    assert!(!sends(&Event::NeedsTrust, now + Duration::from_secs(3600)), "once until cleared");
    let restarted = Event::DaemonRestarted { recent: 1, suppressed: 0 };
    assert!(sends(&restarted, now));
    assert!(!sends(&restarted, now + Duration::from_secs(60)));
    assert!(sends(&restarted, now + ictl_notify::run_state::ALERT_COOLDOWN));
    assert!(sends(&Event::UnlockDisabled, now) && sends(&Event::UnlockDisabled, now), "every device's own");
}

#[tokio::test]
async fn flush_without_channels_logs_and_sends_nothing() {
    let r = rig(device()).await;
    assert!(!r.d.cfg.notify.any());
    let mut g = r.d.inner.lock().await;
    g.alerts.push(Event::UnlockDisabled);
    g.alerts.push(Event::NeedsTrust);
    g.alerts.push(Event::NeedsTrust);
    r.d.flush_alerts(&mut g);
    assert!(g.alerts.take().is_empty(), "the outbox emptied");
    assert!(g.alerts.dedup.was_sent("unlock"));
    drop(g);
    assert_eq!(r.d.sends.pending(), 0, "nothing sent");
    let told = told(&r.d);
    assert_eq!(told.len(), 2, "the second NeedsTrust held back: {told:?}");
    // the device by its name, never its id
    let name = r.d.inner.lock().await.current.as_ref().unwrap().info.name.clone();
    assert!(told.iter().all(|(title, _)| title.contains(&name) && !title.contains("emulator:")), "{told:?}");
}

#[tokio::test]
async fn a_configured_channel_sends_in_the_background() {
    let tmp = tempfile::tempdir().unwrap();
    let mut cfg = config(tmp.path());
    cfg.notify.slack_webhook = Some(closed_slack());
    let d = Daemon::new(cfg);
    let mut g = d.inner.lock().await;
    g.alerts.push(Event::AgentBack);
    d.flush_alerts(&mut g);
    drop(g);
    assert_eq!(d.sends.pending(), 1, "sent in the background, after the device lock went");
    // no device controlled: Android, in the daemon's own language
    let title = ictl_l10n::in_own_lang(|| Event::AgentBack.title_body("Android").0);
    assert_eq!(told(&d), [(title, ictl_l10n::in_own_lang(|| Event::AgentBack.title_body("Android").1))]);
    d.sends.drain(NOTIFY_DRAIN).await;
    assert_eq!(d.sends.pending(), 0);
}

#[tokio::test(start_paused = true)]
async fn shutdown_waits_for_a_send_at_most_two_seconds() {
    let sends = Sends::default();
    sends.spawn(async {});
    let t0 = tokio::time::Instant::now();
    sends.drain(NOTIFY_DRAIN).await;
    assert_eq!(t0.elapsed(), Duration::ZERO, "a send done isn't waited for");
    let sends = Sends::default();
    sends.spawn(std::future::pending());
    sends.drain(NOTIFY_DRAIN).await;
    assert_eq!(t0.elapsed(), NOTIFY_DRAIN, "one that hangs is given up after the budget");
    sends.spawn(async {});
    assert_eq!(sends.pending(), 0, "none started once the drain began");
}

#[tokio::test]
async fn an_unanswered_question_is_told() {
    let r = rig(device()).await;
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let listener = tokio::spawn(tell_unanswered(Arc::downgrade(&r.d), rx));
    tx.send(ictl_tasks::Unanswered {
        task: "t1".into(),
        title: "Message Mom".into(),
        step: 3,
        action: "Send a message".into(),
    })
    .unwrap();
    drop(tx);
    tokio::time::timeout(Duration::from_secs(5), listener).await.expect("the listener ended").unwrap();
    let told = told(&r.d);
    assert_eq!(told.len(), 1, "{told:?}");
    let (_, body) = &told[0];
    assert!(body.contains("Message Mom") && body.contains("Send a message"), "{body}");
    assert!(r.d.inner.lock().await.alerts.take().is_empty(), "flushed");
}

/// The agent told down passes a check: told back, once
#[tokio::test]
async fn an_agent_ready_after_down_is_told_back() {
    let r = rig(device()).await;
    let mut g = r.d.inner.lock().await;
    let down = (1..=3).filter_map(|i| g.alerts.agent.failed(&format!("start {i}"))).count();
    assert_eq!(down, 1);
    r.d.supervise(&mut g).await;
    r.d.supervise(&mut g).await;
    r.d.flush_alerts(&mut g);
    drop(g);
    let name = r.d.inner.lock().await.current.as_ref().unwrap().info.name.clone();
    assert_eq!(told(&r.d), [ictl_l10n::in_own_lang(|| Event::AgentBack.title_body(&name))]);
}

#[tokio::test]
async fn snapshot_says_whether_notify_is_configured() {
    let tmp = tempfile::tempdir().unwrap();
    let mut cfg = config(tmp.path());
    assert!(!Daemon::new(cfg.clone()).snapshot().notify_configured);
    cfg.notify.slack_webhook = Some(SLACK.into());
    let d = Daemon::new(cfg);
    d.publish(&*d.inner.lock().await);
    assert!(d.snapshot().notify_configured, "kept through a publish");
}
