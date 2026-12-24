//! `iphone-control doctor` for an Android phone: what is found, said the way the iOS daemon says it
//! (`ictl-daemon/src/doctor.rs`): a `== group` line, then one item per line led by `✅ ` / `⚠️ ` / `❌ ` / `ℹ️ `, and
//! under a problem a hint line `     → `.
//!
//! [`report`] is a pure function over facts already gathered (adb, the APKs, the device's settings), so it can be
//! tested without a device. It only reads: no hint says that doctor changes a setting; each says where the user does.
//!
//! The facts are gathered by [`Daemon::doctor_host`] (this computer: adb and the APKs, before the device lock is
//! taken, so doctor answers while the phone is busy) and [`Daemon::doctor_device`] (the phone, under the lock). Every
//! read is bounded and an answer that fails is that line's `Err` alone: doctor never hangs on a silent adb or phone.
//! Only `settings get`, `dumpsys package` and `getprop` are sent to the device, and the agent already running is asked
//! its `/status`: doctor starts, stops and installs nothing.

use std::path::{Path, PathBuf};
use std::time::Duration;

use ictl_android::adb::{Adb, AdbTarget, EndpointState};
use ictl_android::agent::{self, AGENT_VERSION, SERVER_APK_SHA256, TEST_APK_SHA256};
use ictl_android::identity::DeviceId;
use ictl_android::oem::{self, OemProfile};
use ictl_l10n::{tr, trf};
use ictl_protocol::{DeviceState, env};

use crate::config::ApkSource;
use crate::core::{Daemon, Inner, describe_state};
use crate::devices::{self, Found, PropsCache, device_label, discover_within};

/// The profile of a maker that has none of its own ([`oem::detect`])
const GENERIC_PROFILE: &str = "generic";
/// The longest one of the phone's answers may take: a read that doesn't answer is that line's warning
const READ_TIMEOUT: Duration = Duration::from_secs(3);
/// What each adb request made to find the phones may take (the device list, a phone's properties)
const DISCOVER_EACH: Duration = Duration::from_secs(5);
/// What finding the phones may take in all, however many there are
const DISCOVER_TOTAL: Duration = Duration::from_secs(10);

/// What is true of the host, whether or not a phone is there
pub(crate) struct HostFacts {
    /// What adb reaches, or why it can't be asked
    pub adb: Result<Found, String>,
    pub apks: ApkFacts,
}

/// The agent's APKs on the host
pub(crate) struct ApkFacts {
    pub source: ApkSource,
    /// `verify_apk`'s own error for the server APK (it names the hash found and the one expected, or the read error)
    pub server: Result<(), String>,
    /// The same for the test APK
    pub test: Result<(), String>,
    /// (server, test)
    pub paths: (PathBuf, PathBuf),
}

/// What is true of the device being controlled
pub(crate) struct DeviceFacts {
    /// How the device is named to the user (model and Android version)
    pub label: String,
    /// The AVD's name, for an emulator
    pub emulator_avd: Option<String>,
    pub oem: &'static OemProfile,
    pub agent_state: AgentFacts,
    /// The agent's version on the device: `Ok(None)` when it is not installed
    pub installed_version: Result<Option<String>, String>,
    /// `settings get global stay_on_while_plugged_in`
    pub stay_on: Result<String, String>,
    /// `settings get global adb_allowed_connection_time`, milliseconds
    pub adb_auth_timeout: Result<String, String>,
    /// A tool was refused at a lock screen with a passcode
    pub passcode_seen: bool,
    /// A passcode is saved for this device: its file holds a PIN. The file is read only to check that; the passcode
    /// is never printed
    pub passcode_saved: bool,
    /// Auto-unlock was switched off for this device after a failed unlock (`iphone-control unlock-reset` clears it)
    pub unlock_disabled: bool,
}

pub(crate) enum AgentFacts {
    /// Up, and its `/status` answered doctor, with no check of the supervisor missed since the last that passed
    Ready,
    /// Up as far as the state goes, but it didn't answer doctor, or missed the supervisor's last check: the
    /// supervisor starts it again after a few in a row
    NotAnswering,
    Starting {
        last_error: Option<String>,
    },
}

/// `stay_on_while_plugged_in` never set: off
const STAY_ON_UNSET: &str = "0";
/// `adb_allowed_connection_time` never set: Android's default, 7 days in milliseconds (the timeout is on)
const ADB_AUTH_TIMEOUT_UNSET: &str = "604800000";

/// What a setting printed, when it is a plain integer (trimmed). `settings get` prints `null` for a setting never
/// changed: that is the setting's default, `unset`. An error's text, or nothing, is no value at all, and [`report`]
/// would take it for "on"
pub(crate) fn plain_integer(text: &str, unset: &str) -> Result<String, String> {
    let shown = text.trim();
    if shown == "null" {
        return Ok(unset.to_owned());
    }
    if shown.is_empty() {
        return Err(tr!("没有输出", "it printed nothing").into());
    }
    if shown.parse::<i64>().is_err() {
        let shown: String = shown.lines().next().unwrap_or_default().chars().take(80).collect();
        return Err(trf!("读到的不是数字：{shown}", "not a number: {shown}"));
    }
    Ok(shown.to_owned())
}

/// `settings get global <key>`, a plain integer (`unset` when it was never set) or why not
async fn read_setting(adb: &Adb, target: &AdbTarget, key: &str, unset: &str) -> Result<String, String> {
    let cmd = format!("settings get global {key}");
    let out = adb.shell(target.clone(), &cmd, READ_TIMEOUT).await.map_err(|e| e.to_string())?;
    if out.code != 0 {
        let (code, err) = (out.code, String::from_utf8_lossy(&out.stderr).trim().to_owned());
        return Err(if err.is_empty() {
            trf!("退出码 {code}", "exit code {code}")
        } else {
            trf!("退出码 {code}：{err}", "exit code {code}: {err}")
        });
    }
    plain_integer(&out.text(), unset)
}

impl Daemon {
    /// The facts of this computer: what adb reaches and the agent's APKs. Taken before the device lock, so a busy
    /// phone doesn't hold them up, and bounded ([`DISCOVER_TOTAL`])
    pub(crate) async fn doctor_host(&self) -> HostFacts {
        let found = async {
            let mut cache = PropsCache::new();
            let found = discover_within(&self.cfg.adb, &mut cache, DISCOVER_EACH);
            match tokio::time::timeout(DISCOVER_TOTAL, found).await {
                Ok(r) => r.map_err(|e| e.to_string()),
                Err(_) => Err(tr!("adb 没有及时回答", "adb didn't answer in time").into()),
            }
        };
        let paths = self.cfg.agent_apks.clone();
        let check = {
            let paths = paths.clone();
            // hashing two files of some MB: not on the async threads
            tokio::task::spawn_blocking(move || {
                (agent::verify_apk(&paths.0, SERVER_APK_SHA256), agent::verify_apk(&paths.1, TEST_APK_SHA256))
            })
        };
        let (adb, checked) = tokio::join!(found, check);
        let (server, test) = checked.unwrap_or_else(|e| {
            let e = e.to_string();
            (Err(e.clone()), Err(e))
        });
        HostFacts { adb, apks: ApkFacts { source: self.cfg.agent_source.clone(), server, test, paths } }
    }

    /// The facts of the device controlled, read with the device lock held; `None` when there is none. Only reads
    /// (`settings get`, `dumpsys package`, and the running agent's `/status`), each with its own timeout
    /// ([`READ_TIMEOUT`]), all at once. Nothing is started, stopped or installed
    pub(crate) async fn doctor_device(&self, g: &mut Inner) -> Option<DeviceFacts> {
        let g: &Inner = g;
        let current = g.current.as_ref()?;
        let adb = &self.cfg.adb;
        let target = AdbTarget::new(current.serial.clone(), current.transport_id);
        let version = async {
            devices::within(READ_TIMEOUT, agent::installed_version(adb, target.clone()))
                .await
                .map_err(|e| e.to_string())
        };
        // the state stays `Ready` for a while after the agent stops answering (the supervisor lets it miss a few
        // checks): the agent itself is asked, as the supervisor asks it
        let answers = async {
            match g.agent_surface() {
                Some(dev) if matches!(g.state, DeviceState::Ready) => {
                    tokio::time::timeout(READ_TIMEOUT, dev.alive()).await.unwrap_or(false)
                }
                _ => false,
            }
        };
        let (installed_version, stay_on, adb_auth_timeout, answers) = tokio::join!(
            version,
            read_setting(adb, &target, "stay_on_while_plugged_in", STAY_ON_UNSET),
            read_setting(adb, &target, "adb_allowed_connection_time", ADB_AUTH_TIMEOUT_UNSET),
            answers,
        );
        let agent_state = match &g.state {
            DeviceState::Ready if answers && g.agent.missed_checks() == 0 => AgentFacts::Ready,
            DeviceState::Ready => AgentFacts::NotAnswering,
            DeviceState::WdaStarting { last_error } => AgentFacts::Starting { last_error: last_error.clone() },
            other => AgentFacts::Starting { last_error: Some(describe_state(other)) },
        };
        Some(DeviceFacts {
            label: device_label(&current.info),
            emulator_avd: match &current.id {
                DeviceId::Emulator(avd) => Some(avd.clone()),
                DeviceId::Real(_) => None,
            },
            oem: oem::detect(&current.props),
            agent_state,
            installed_version,
            stay_on,
            adb_auth_timeout,
            passcode_seen: g.unlock.passcode_at.is_some(),
            passcode_saved: g.secrets.has_passcode(&current.id),
            unlock_disabled: g.secrets.flag(&current.id).is_disabled(),
        })
    }
}

/// A hint under an item
fn hinted(item: impl std::fmt::Display, hint: &str) -> String {
    format!("{item}\n     → {hint}")
}

/// The report, one line (or an item and its hint) per element, groups in the order adb, device, agent, settings, maker
pub(crate) fn report(host: &HostFacts, device: Option<&DeviceFacts>) -> String {
    let mut out: Vec<String> = Vec::new();
    out.push("== adb".into());
    let found = adb_group(&host.adb, &mut out);
    // with adb unreachable nothing can be said of a device: no group
    if let Some(found) = found {
        out.push(tr!("== 设备", "== Device").into());
        match device {
            Some(d) => device_group(d, &mut out),
            None => no_device_group(found, &mut out),
        }
    }
    out.push("== Android agent".into());
    apk_lines(&host.apks, &mut out);
    if let Some(d) = device {
        agent_lines(d, &mut out);
        out.push(tr!("== 设备设置", "== Device settings").into());
        settings_lines(d, &mut out);
        maker_group(d.oem, &mut out);
    }
    out.join("\n")
}

/// The adb lines; the devices adb reaches when it answered
fn adb_group<'a>(adb: &'a Result<Found, String>, out: &mut Vec<String>) -> Option<&'a Found> {
    match adb {
        Ok(found) => {
            out.push(tr!("✅ adb 服务在运行", "✅ The adb server is running").into());
            for w in &found.warnings {
                out.push(format!("⚠️ {w}"));
            }
            Some(found)
        }
        Err(e) => {
            out.push(hinted(
                trf!("❌ 连不上 adb：{e}", "❌ Can't reach adb: {e}"),
                tr!(
                    "先运行 adb start-server；没有安装的话：macOS 用 brew install --cask android-platform-tools，Debian/Ubuntu 用 sudo apt install adb",
                    "run adb start-server; if adb isn't installed: on macOS brew install --cask android-platform-tools, on Debian/Ubuntu sudo apt install adb"
                ),
            ));
            None
        }
    }
}

/// Nothing is being controlled: what adb lists and why it can't be used, or that it lists nothing
fn no_device_group(found: &Found, out: &mut Vec<String>) {
    for ep in &found.unusable {
        let serial = &ep.serial;
        out.push(match &ep.state {
            EndpointState::Unauthorized => hinted(
                trf!("❌ {serial} 还没有授权这台电脑", "❌ {serial} hasn't authorized this computer"),
                tr!(
                    "解锁手机，在“允许 USB 调试吗？”的弹窗里点允许（可勾选“一律允许”）；没有弹窗就拔掉数据线重新插上",
                    "unlock the phone and tap Allow on the \"Allow USB debugging?\" dialog (you can tick Always allow); if no dialog shows, unplug the cable and plug it in again"
                ),
            ),
            EndpointState::Offline => hinted(
                trf!("❌ {serial} 离线", "❌ {serial} is offline"),
                tr!(
                    "重新插拔数据线；仍然离线就运行 adb kill-server 再 adb start-server",
                    "unplug and replug the cable; if it stays offline, run adb kill-server and then adb start-server"
                ),
            ),
            EndpointState::NoPermissions(why) => hinted(
                trf!("❌ {serial} 没有权限访问：{why}", "❌ No permission to access {serial}: {why}"),
                tr!(
                    "Linux 上要给这个 USB 设备配 udev 规则（装 android-sdk-platform-tools-common，或为它的厂商 ID 写一条规则），然后重新插拔",
                    "on Linux this USB device needs a udev rule (install android-sdk-platform-tools-common, or write a rule for its vendor id), then replug it"
                ),
            ),
            EndpointState::Other(state) => hinted(
                trf!("⚠️ {serial} 处于「{state}」状态，用不了", "⚠️ {serial} is in state \"{state}\" and can't be used"),
                tr!("让手机正常开机进入系统", "boot the phone normally into Android"),
            ),
            // listed as unusable yet usable: nothing to explain
            EndpointState::Device => format!("ℹ️ {serial}"),
        });
    }
    if found.unusable.is_empty() && found.devices.is_empty() {
        out.push(hinted(
            tr!("❌ adb 没找到手机", "❌ adb found no phone"),
            tr!(
                "在手机“设置 > 关于手机”里连点版本号 7 次打开开发者选项，再打开“USB 调试”，插上数据线并在手机上点允许；或者启动一个模拟器",
                "on the phone, tap Build number 7 times in Settings > About phone to get Developer options, turn on USB debugging, plug in the cable and tap Allow on the phone; or start an emulator"
            ),
        ));
    } else if !found.devices.is_empty() {
        let n = found.devices.len();
        out.push(trf!(
            "ℹ️ adb 看到 {n} 台可用的设备，但此刻没有在控制其中任何一台",
            "ℹ️ adb sees {n} usable device(s), but none is being controlled right now"
        ));
    }
}

fn device_group(d: &DeviceFacts, out: &mut Vec<String>) {
    let label = &d.label;
    out.push(format!("✅ {label}"));
    if let Some(avd) = &d.emulator_avd {
        out.push(trf!("ℹ️ 这是模拟器（AVD：{avd}）", "ℹ️ This is an emulator (AVD: {avd})"));
    }
}

/// The phone's own settings that matter. doctor only reads them: each hint says where the user changes one
fn settings_lines(d: &DeviceFacts, out: &mut Vec<String>) {
    if d.passcode_saved && d.unlock_disabled {
        out.push(hinted(
            tr!("❌ 一次解锁失败后，自动解锁已关闭", "❌ Auto-unlock is off after a failed unlock"),
            tr!(
                "先确认保存的密码是对的（iphone-control passcode set 可以重设），再运行 iphone-control unlock-reset",
                "check the saved passcode is the right one (iphone-control passcode set saves it again), then run iphone-control unlock-reset"
            ),
        ));
    } else if d.passcode_saved {
        out.push(
            tr!("✅ 自动解锁：已为这台手机保存锁屏密码", "✅ Auto-unlock: a passcode is saved for this phone").into(),
        );
    } else if d.passcode_seen {
        out.push(
            tr!(
                "ℹ️ 手机设了锁屏密码：运行 iphone-control passcode set 保存它，就能自动解锁",
                "ℹ️ The phone has a lock-screen passcode; save it with iphone-control passcode set to unlock automatically"
            )
            .into(),
        );
    }
    stay_awake_and_adb_auth(d, out);
}

fn dir_of(path: &Path) -> String {
    path.parent().unwrap_or(path).display().to_string()
}

/// The two APKs: where they were found, or what is wrong with them and who is to fix it
fn apk_lines(apks: &ApkFacts, out: &mut Vec<String>) {
    let errors: Vec<String> = [("server", &apks.server), ("test", &apks.test)]
        .into_iter()
        .filter_map(|(which, r)| r.as_ref().err().map(|e| format!("{which}: {e}")))
        .collect();
    let why = errors.join("; ");
    let (server_var, test_var) = (env::U2_SERVER_APK, env::U2_TEST_APK);
    let setup = tr!(
        "运行 iphone-control setup 下载代理 APK（iphone-control update 之后版本变了，也要再运行一次）",
        "run iphone-control setup to download the agent APKs (also after iphone-control update, which changes their version)"
    );
    out.push(match (&apks.source, errors.is_empty()) {
        // `Missing` is what was found when the daemon started: both files checking out now were downloaded since
        // (by setup, to the data directory's paths), and are used from there
        (ApkSource::Missing, false) => hinted(
            trf!(
                "❌ 找不到与 {AGENT_VERSION} 版匹配的代理 APK（{why}）",
                "❌ No agent APKs matching version {AGENT_VERSION} found ({why})"
            ),
            setup,
        ),
        // setup never downloads over what the user named: the fix is theirs
        (ApkSource::Env, false) => hinted(
            trf!(
                "❌ {server_var} / {test_var} 指向的文件不能用（{why}）",
                "❌ The files {server_var} / {test_var} point to can't be used ({why})"
            ),
            tr!(
                "改正这两个环境变量，或换成正确的文件；setup 不会覆盖你指定的文件",
                "fix the two variables or the files they name; setup won't download over files you chose"
            ),
        ),
        (ApkSource::Env, true) => {
            trf!("✅ 代理 APK 来自 {server_var} / {test_var}", "✅ The agent APKs come from {server_var} / {test_var}")
        }
        (_, false) => hinted(trf!("❌ 代理 APK 不能用（{why}）", "❌ The agent APKs can't be used ({why})"), setup),
        (ApkSource::DataDir | ApkSource::Missing, true) => {
            let dir = dir_of(&apks.paths.0);
            trf!("✅ 代理 APK 在 {dir}（{AGENT_VERSION} 版）", "✅ Agent APKs in {dir} (version {AGENT_VERSION})")
        }
        (ApkSource::Bundled(dir), true) => {
            let dir = dir.display();
            trf!(
                "✅ 代理 APK 随安装包放在 {dir}（{AGENT_VERSION} 版）",
                "✅ Agent APKs shipped with the install, in {dir} (version {AGENT_VERSION})"
            )
        }
    });
}

/// The agent on the device: its version, and whether it is up
fn agent_lines(d: &DeviceFacts, out: &mut Vec<String>) {
    out.push(match &d.installed_version {
        Ok(Some(v)) if v == AGENT_VERSION => trf!("✅ 手机上的代理是 {v} 版", "✅ The agent on the phone is version {v}"),
        Ok(Some(v)) => hinted(
            trf!(
                "⚠️ 手机上的代理是 {v} 版，当前需要 {AGENT_VERSION} 版",
                "⚠️ The agent on the phone is version {v}, but {AGENT_VERSION} is needed"
            ),
            tr!(
                "下次启动代理时会按本机的 APK 重新安装；若装不上，运行 iphone-control setup 后再试",
                "it is reinstalled from this computer's APKs the next time the agent starts; if that fails, run iphone-control setup and try again"
            ),
        ),
        Ok(None) => tr!(
            "ℹ️ 手机上还没装代理，第一次使用时会自动安装",
            "ℹ️ The agent isn't installed on the phone yet; it is installed the first time it is used"
        )
        .into(),
        Err(e) => trf!("⚠️ 读不到手机上的代理版本：{e}", "⚠️ Couldn't read the agent's version on the phone: {e}"),
    });
    out.push(match &d.agent_state {
        AgentFacts::Ready => tr!("✅ 代理在运行，可以控制", "✅ The agent is running and ready").into(),
        AgentFacts::NotAnswering => tr!(
            "⚠️ 代理没有回应；连续几次检查都没有回应的话，守护进程会重新启动它",
            "⚠️ The agent isn't answering; the daemon restarts it after a few missed checks"
        )
        .into(),
        AgentFacts::Starting { last_error: None } => {
            tr!("ℹ️ 代理正在启动，稍等一下再运行 doctor", "ℹ️ The agent is starting; run doctor again in a moment").into()
        }
        AgentFacts::Starting { last_error: Some(e) } => hinted(
            trf!("❌ 代理没能启动：{e}", "❌ The agent didn't start: {e}"),
            tr!(
                "看看手机屏幕上有没有要你点“允许/安装”的弹窗，确认开发者选项里的“USB 调试”（部分品牌还有“USB 调试（安全设置）”）已打开，然后再运行 doctor",
                "look at the phone's screen for a dialog asking you to allow or install, check that USB debugging (on some makers also \"USB debugging (security settings)\") is on in Developer options, then run doctor again"
            ),
        ),
    });
}

/// Stay awake and the adb authorization timeout, as read
fn stay_awake_and_adb_auth(d: &DeviceFacts, out: &mut Vec<String>) {
    out.push(match &d.stay_on {
        Ok(v) if v.trim() == "0" => hinted(
            tr!("⚠️ “保持唤醒”没开：充电时屏幕会熄灭", "⚠️ Stay awake is off: the screen turns off while charging"),
            tr!(
                "想让屏幕充电时常亮，请自己在 设置 > 开发者选项 > 保持唤醒状态 里打开",
                "to keep the screen on while charging, turn it on yourself in Settings > Developer options > Stay awake"
            ),
        ),
        Ok(_) => {
            tr!("✅ “保持唤醒”已打开（充电时屏幕常亮）", "✅ Stay awake is on (the screen stays on while charging)")
                .into()
        }
        Err(e) => trf!("⚠️ 读不到“保持唤醒”的设置：{e}", "⚠️ Couldn't read the Stay awake setting: {e}"),
    });
    out.push(match &d.adb_auth_timeout {
        Ok(v) if v.trim() == "0" => tr!("✅ adb 授权不会过期", "✅ adb authorization never expires").into(),
        Ok(_) => hinted(
            tr!(
                "ℹ️ adb 授权会过期，过期后要在手机上重新点允许",
                "ℹ️ adb authorization expires, and then Allow has to be tapped on the phone again"
            ),
            tr!(
                "想不再过期，请自己在 设置 > 开发者选项 里打开“禁用 adb 授权超时”（Disable adb authorization timeout）",
                "to stop it expiring, turn on \"Disable adb authorization timeout\" yourself in Settings > Developer options"
            ),
        ),
        Err(e) => trf!("⚠️ 读不到 adb 授权超时的设置：{e}", "⚠️ Couldn't read the adb authorization timeout: {e}"),
    });
}

/// The maker's own checks, listed as things to look at: nothing here is read from the phone. A maker with no profile
/// of its own (`generic`) is told so; a verified maker with no checks of its own (Google) has no group
fn maker_group(oem: &OemProfile, out: &mut Vec<String>) {
    if oem.name == GENERIC_PROFILE {
        out.push(tr!("== 品牌", "== Maker").into());
        out.push(
            tr!(
                "ℹ️ 没有与这台手机的品牌匹配的配置，只做通用的检查",
                "ℹ️ No maker profile matches this phone; only the generic checks are used"
            )
            .into(),
        );
    } else if oem.doctor.is_empty() && oem.verified {
        return;
    } else {
        let mut name = oem.name.clone();
        if let Some(first) = name.get_mut(..1) {
            first.make_ascii_uppercase();
        }
        out.push(trf!("== {name}（品牌）", "== {name} (maker)"));
    }
    if !oem.verified {
        out.push(
            tr!(
                "ℹ️ 这个品牌的检查项未在该品牌真机上验证，仅供参考",
                "ℹ️ This maker's checks are not verified on a device of this maker; take them as pointers"
            )
            .into(),
        );
    }
    for c in &oem.doctor {
        let (title, hint) = if ictl_l10n::is_en() { (&c.title_en, &c.hint_en) } else { (&c.title_zh, &c.hint_zh) };
        out.push(hinted(trf!("ℹ️ 请看看是否：{title}", "ℹ️ Check whether: {title}"), hint));
    }
}

#[cfg(test)]
mod tests;
