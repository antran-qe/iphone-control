//! The first-run guide: `iphone-control` with no arguments.
//!
//! Until setup has been completed once it walks the user through everything, one step at a time, in a terminal:
//! language, proxy, the background service, the phone (iOS: pairing, Developer Mode, Apple ID, WebDriverAgent; Android: USB
//! debugging, the agent's APKs), the optional auto-unlock passcode and notifications, and registering the MCP server with Claude Code and Codex.
//! Steps that are already done say so and move on, so it is safe to run again. Settings go to
//! `~/.config/iphone-control/env` ([`crate::envfile`]); the daemon is restarted when they change.
//!
//! When it is done it leaves a marker ([`marker`]); from then on `iphone-control` only makes sure the daemon runs
//! and shows the status. `iphone-control setup --reconfigure` redoes all of it or one part.

use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::bail;
use ictl_daemon::protocol::platform::Platform;
use ictl_l10n::Lang;

use crate::envfile::{self, EnvFile};
use crate::{Cli, service};

#[cfg_attr(windows, path = "guide/terminal_win.rs")]
mod terminal;
pub(crate) use terminal::ask_yes;
use terminal::choose;

/// Esc dismisses the guide. Ctrl+C also tells the calling shell it was interrupted.
fn finish(result: anyhow::Result<()>) -> anyhow::Result<()> {
    match result {
        Err(error) if error.is::<terminal::Cancelled>() => {
            println!(
                "\n{}",
                ictl_l10n::tr!(
                    "已取消当前向导。已保存的设置和已完成的步骤会保留；当前未保存的输入会丢弃。重新运行可继续设置。",
                    "Setup cancelled. Saved settings and completed steps are kept; unsaved input is discarded. Run setup again to continue."
                )
            );
            if error.downcast_ref::<terminal::Cancelled>() == Some(&terminal::Cancelled::Interrupt) {
                std::process::exit(128 + libc::SIGINT);
            }
            Ok(())
        }
        other => other,
    }
}

fn marker() -> PathBuf {
    envfile::config_dir().join("setup-done")
}

pub fn done() -> bool {
    marker().is_file()
}

fn mark_done() -> anyhow::Result<()> {
    std::fs::create_dir_all(envfile::config_dir())?;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs();
    std::fs::write(marker(), format!("version={}\ncompleted_at={now}\n", env!("CARGO_PKG_VERSION")))?;
    Ok(())
}

fn heading(zh: &str, en: &str) {
    println!("\n━━ {} ━━", if ictl_l10n::is_en() { en } else { zh });
}

fn need_terminal() -> anyhow::Result<()> {
    // Keep setup's existing safety boundary: piped answers must not start
    // services or change a device. TERM=dumb still works with line prompts.
    if !std::io::stdin().is_terminal() {
        bail!(
            "{}",
            ictl_l10n::tr!(
                "设置要在终端里交互完成：直接在终端里运行 iphone-control",
                "Setup is interactive: run iphone-control in a terminal"
            )
        );
    }
    Ok(())
}

/// `iphone-control` with no arguments
pub async fn first_run(cli: &Cli) -> anyhow::Result<()> {
    finish(first_run_inner(cli).await)
}

async fn first_run_inner(cli: &Cli) -> anyhow::Result<()> {
    if done() {
        return already_set_up(cli).await;
    }
    need_terminal()?;
    println!(
        "{}",
        ictl_l10n::tr!(
            "欢迎使用 iphone-control。接下来一步步完成设置，已经做好的步骤会自动跳过，中途退出后再运行 iphone-control 会接着做。",
            "Welcome to iphone-control. Setup goes step by step; steps already done are skipped, and if you stop halfway, running iphone-control again picks up where you left."
        )
    );
    full(cli).await
}

/// `iphone-control setup [--reconfigure]`
pub async fn setup(cli: &Cli, reconfigure: bool) -> anyhow::Result<()> {
    finish(setup_inner(cli, reconfigure).await)
}

async fn setup_inner(cli: &Cli, reconfigure: bool) -> anyhow::Result<()> {
    need_terminal()?;
    if !reconfigure {
        return full(cli).await;
    }
    let platform = crate::cli_platform();
    let items = reconfigure_items(platform);
    let labels: Vec<&str> = items.iter().map(|(_, label)| *label).collect();
    let pick = choose(ictl_l10n::tr!("要重新设置哪一项？", "What do you want to set up again?"), &labels, 0)?;
    let mut env = EnvFile::open(&envfile::path())?;
    match items[pick].0 {
        Item::All => return full_with(cli, true).await,
        Item::Language => {
            if language(&mut env, true)? {
                env.save()?;
                daemon(cli, true, platform).await?;
            }
        }
        Item::Proxy => {
            if proxy(&mut env, true, platform)? {
                env.save()?;
                daemon(cli, true, platform).await?;
            }
        }
        Item::Service => reinstall_service(cli, platform).await?,
        Item::AppleId => {
            daemon(cli, false, platform).await?;
            crate::login(&cli.data_dir, None).await?;
            println!("{}", ictl_l10n::tr!("用新的账号重签 WDA…", "Re-signing WDA with the account…"));
            crate::client::print_text(&cli.socket, ictl_daemon::protocol::Request::Resign { force: true }).await?;
        }
        Item::Phone => {
            daemon(cli, false, platform).await?;
            match platform {
                Platform::Ios => {
                    let udid = crate::device_setup(cli).await?;
                    offer_wifi(cli, udid).await?;
                }
                Platform::Android => crate::android_setup::phone(cli).await?,
            }
        }
        Item::Passcode => {
            daemon(cli, false, platform).await?;
            passcode(cli, true, platform).await?;
        }
        Item::Notify => {
            notify_step(cli, &mut env, true, platform).await?;
        }
        Item::Mcp => register_mcp(cli, true)?,
    }
    println!("\n{}", ictl_l10n::tr!("完成。", "Done."));
    Ok(())
}

async fn full(cli: &Cli) -> anyhow::Result<()> {
    full_with(cli, false).await
}

/// A part of `--reconfigure`'s menu
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Item {
    All,
    Language,
    Proxy,
    Service,
    AppleId,
    Phone,
    Passcode,
    Notify,
    Mcp,
}

/// The menu of `setup --reconfigure` for `platform`: an Android phone has no Apple ID
fn reconfigure_items(platform: Platform) -> Vec<(Item, &'static str)> {
    let all = (Item::All, ictl_l10n::tr!("全部重新走一遍", "All of it"));
    let language = (Item::Language, ictl_l10n::tr!("语言", "Language"));
    let proxy = (Item::Proxy, ictl_l10n::tr!("代理", "Proxy"));
    let service = (Item::Service, ictl_l10n::tr!("后台服务", "Background service"));
    let notify = (Item::Notify, ictl_l10n::tr!("通知", "Notifications"));
    let mcp = (Item::Mcp, ictl_l10n::tr!("注册 MCP（Claude Code、Codex）", "MCP registration (Claude Code, Codex)"));
    let passcode = (Item::Passcode, ictl_l10n::tr!("自动解锁密码", "Auto-unlock passcode"));
    match platform {
        Platform::Ios => vec![
            all,
            language,
            proxy,
            service,
            (
                Item::AppleId,
                ictl_l10n::tr!("Apple ID（重新登录并重签 WDA）", "Apple ID (sign in again and re-sign WDA)"),
            ),
            (Item::Phone, ictl_l10n::tr!("手机（配对、开发者模式、安装 WDA）", "Phone (pairing, Developer Mode, WDA)")),
            passcode,
            notify,
            mcp,
        ],
        Platform::Android => vec![
            all,
            language,
            proxy,
            service,
            (
                Item::Phone,
                ictl_l10n::tr!("手机（连接、USB 调试、agent 的 APK）", "Phone (connection, USB debugging, agent APKs)"),
            ),
            passcode,
            notify,
            mcp,
        ],
    }
}

/// A step of the full setup
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Language,
    Proxy,
    Service,
    Phone,
    Passcode,
    Notify,
    Mcp,
}

impl Step {
    /// The heading it is announced with: Chinese first, English second
    fn heading(self) -> (&'static str, &'static str) {
        match self {
            Step::Language => ("语言 / Language", "Language / 语言"),
            Step::Proxy => ("代理", "Proxy"),
            Step::Service => ("后台服务", "Background service"),
            Step::Phone => ("手机", "Phone"),
            Step::Passcode => ("自动解锁（可选）", "Auto-unlock (optional)"),
            Step::Notify => ("通知（可选）", "Notifications (optional)"),
            Step::Mcp => ("注册 MCP", "MCP registration"),
        }
    }
}

/// The steps after the platform question, in order. Both platforms ask for the auto-unlock passcode; an Android
/// phone has no Apple ID or Wi-Fi, which are part of the iOS phone step
fn full_steps(_platform: Platform) -> Vec<Step> {
    vec![Step::Language, Step::Proxy, Step::Service, Step::Phone, Step::Passcode, Step::Notify, Step::Mcp]
}

/// Writes the platform into the settings: Android is `ICTL_PLATFORM=android`, iOS leaves no key, so a file that
/// never named one stays as it was. Returns whether the file changed
fn set_platform(env: &mut EnvFile, platform: Platform) -> anyhow::Result<bool> {
    env.set(ictl_daemon::protocol::env::PLATFORM, (platform == Platform::Android).then_some(platform.as_str()))
}

/// Asks which platform this machine controls (the one in use is the default) and writes the answer. Returns it, and
/// whether the file changed. Asked on both platforms, forced or not: the answer is what the rest of the run goes by
fn platform_step(env: &mut EnvFile) -> anyhow::Result<(Platform, bool)> {
    platform_step_with(env, crate::cli_platform(), |default| {
        choose(ictl_l10n::tr!("这台机器控制：", "This machine controls:"), &["iPhone / iPad", "Android"], default)
    })
}

/// [`platform_step`] with the question given: it is asked the index of the platform to offer first (0 iOS, 1 Android)
/// and answers with the one chosen
fn platform_step_with(
    env: &mut EnvFile,
    current: Platform,
    ask: impl FnOnce(usize) -> anyhow::Result<usize>,
) -> anyhow::Result<(Platform, bool)> {
    let platform = if ask(usize::from(current == Platform::Android))? == 1 { Platform::Android } else { Platform::Ios };
    Ok((platform, set_platform(env, platform)?))
}

/// Every step; `force` asks again about the optional ones that are already set
async fn full_with(cli: &Cli, force: bool) -> anyhow::Result<()> {
    let mut env = EnvFile::open(&envfile::path())?;

    heading("设备平台", "Platform");
    // saved with the language and the proxy below: cancelling before then leaves the settings as they were
    let (platform, mut changed) = platform_step(&mut env)?;

    let mut udid = None;
    for step in full_steps(platform) {
        let (zh, en) = step.heading();
        heading(zh, en);
        match step {
            // Save these together immediately before applying them to the daemon.
            // Cancelling at the proxy menu leaves the previous settings intact.
            Step::Language => changed |= language(&mut env, force)?,
            Step::Proxy => {
                changed |= proxy(&mut env, force, platform)?;
                if changed {
                    env.save()?;
                }
            }
            Step::Service => daemon(cli, changed, platform).await?,
            Step::Phone => match platform {
                Platform::Ios => udid = Some(crate::device_setup(cli).await?),
                Platform::Android => crate::android_setup::phone(cli).await?,
            },
            Step::Passcode => passcode(cli, force, platform).await?,
            Step::Notify => notify_step(cli, &mut env, force, platform).await?,
            Step::Mcp => register_mcp(cli, force)?,
        }
    }

    mark_done()?;
    if let Some(udid) = udid {
        offer_wifi(cli, udid).await?;
    }
    heading("完成", "All set");
    println!(
        "{}",
        ictl_l10n::trf!(
            "设置保存在 {}，以后直接运行 iphone-control 就能查看状态，不用再设置。\n\
             - 在 AI 客户端里使用：开一个新的 Claude Code 或 Codex 会话，试着说「打开时钟，切到秒表并启动」\n\
             - 在浏览器里看画面、操作手机、交给本机的 AI 执行任务：iphone-control viewer\n\
             - 改设置：iphone-control setup --reconfigure",
            "Settings are in {}. From now on, running iphone-control just shows the status; no more setup.\n\
             - In an AI client: open a new Claude Code or Codex session and ask, for example, “Open Clock, switch to the stopwatch and start it”\n\
             - In a browser, to watch and control the phone and hand tasks to a local AI: iphone-control viewer\n\
             - To change settings: iphone-control setup --reconfigure",
            envfile::path().display()
        )
    );
    Ok(())
}

pub(crate) async fn offer_wifi(cli: &Cli, udid: String) -> anyhow::Result<()> {
    match configure_optional_wifi(cli, &udid).await {
        Err(e) if !e.is::<terminal::Cancelled>() => {
            eprintln!(
                "{}",
                ictl_l10n::trf!(
                    "Wi-Fi 设置未完成：{e}。稍后可用 USB 接回手机，运行 iphone-control wifi on {udid}。",
                    "Wi-Fi setup was not completed: {e}. Reconnect USB and run iphone-control wifi on {udid} to retry."
                )
            );
            Ok(())
        }
        result => result,
    }
}

async fn configure_optional_wifi(cli: &Cli, udid: &str) -> anyhow::Result<()> {
    let snapshot = crate::client::snapshot(&cli.socket).await?;
    if !should_offer_wifi(&snapshot, udid) {
        return Ok(());
    }
    if ask_yes(
        ictl_l10n::tr!("拔线后也想通过 Wi-Fi 控制这台设备吗？", "Control this device over Wi-Fi after unplugging it?"),
        true,
    )? {
        crate::client::print_text(
            &cli.socket,
            ictl_daemon::protocol::Request::Wifi { udid: Some(udid.to_owned()), on: true },
        )
        .await?;
    }
    Ok(())
}

/// Asked for the device set up, plugged in, not enrolled yet: native or WDA alike (iOS 17 and later; WDA is reached
/// through the tunnel over Wi-Fi, docs/dev/wifi.md 5.5)
fn should_offer_wifi(snapshot: &ictl_daemon::core::Snapshot, udid: &str) -> bool {
    snapshot.link == Some(ictl_device::Link::Usb)
        && snapshot
            .device
            .as_ref()
            .is_some_and(|d| d.udid.eq_ignore_ascii_case(udid) && d.major_version() >= ictl_daemon::WIFI_MIN_IOS)
        && !snapshot.persisted.wifi_enabled(udid)
}

/// Already set up: make sure the daemon runs, then show where things stand
async fn already_set_up(cli: &Cli) -> anyhow::Result<()> {
    if crate::client::snapshot(&cli.socket).await.is_err()
        && let Some(s) = service::find()
    {
        println!("{}", ictl_l10n::tr!("守护进程没在运行，正在启动…", "The daemon isn't running, starting it…"));
        service::start(&s)?;
        wait_daemon(&cli.socket, Duration::from_secs(60)).await;
    }
    crate::status(&cli.socket).await?;
    println!("\n{}", closing_hint(crate::cli_platform()));
    Ok(())
}

/// What is shown under the status once set up: where to go next. The same on both platforms: troubleshooting is
/// `doctor` on Android too
fn closing_hint(_platform: Platform) -> &'static str {
    ictl_l10n::tr!(
        "浏览器控制台：iphone-control viewer · 排查问题：iphone-control doctor · 改设置：iphone-control setup --reconfigure",
        "Control page: iphone-control viewer · Troubleshoot: iphone-control doctor · Change settings: iphone-control setup --reconfigure"
    )
}

/// Asks for the language and switches this run to it. Returns whether the file changed
fn language(env: &mut EnvFile, force: bool) -> anyhow::Result<bool> {
    let current = env.get(ictl_l10n::ENV).and_then(|v| ictl_l10n::parse(&v));
    if let (Some(l), false) = (current, force) {
        ictl_l10n::set(l);
        println!("{}", ictl_l10n::tr!("  中文（已设置）", "  English (already set)"));
        return Ok(false);
    }
    let default = usize::from(current.unwrap_or_else(ictl_l10n::own_lang) == Lang::En);
    let l = if choose("界面语言 / Language", &["中文", "English"], default)? == 1 { Lang::En } else { Lang::Zh };
    ictl_l10n::set(l);
    env.set(ictl_l10n::ENV, Some(l.code()))
}

fn proxy(env: &mut EnvFile, force: bool, platform: Platform) -> anyhow::Result<bool> {
    let current = env.get("HTTPS_PROXY").or_else(|| env.get("HTTP_PROXY"));
    if !force && let Some(p) = &current {
        println!("{}", ictl_l10n::trf!("  已设置：{p}", "  Already set: {p}"));
        return Ok(false);
    }
    println!("{}", proxy_reason(platform));
    if !ask_yes(ictl_l10n::tr!("要用代理吗？", "Use a proxy?"), current.is_some())? {
        let a = env.set("HTTP_PROXY", None)?;
        return Ok(env.set("HTTPS_PROXY", None)? | a);
    }
    let prompt = match &current {
        Some(p) => ictl_l10n::trf!("代理地址（回车保留 {p}）: ", "Proxy URL (Enter keeps {p}): "),
        None => {
            ictl_l10n::tr!("代理地址，例如 http://127.0.0.1:7890 : ", "Proxy URL, e.g. http://127.0.0.1:7890 : ").into()
        }
    };
    let mut url = crate::read_line(&prompt)?;
    if url.is_empty() {
        url = current.unwrap_or_default();
    }
    if !url.is_empty() && !url.contains("://") {
        url = format!("http://{url}");
    }
    let a = env.set("HTTP_PROXY", Some(&url))?;
    Ok(env.set("HTTPS_PROXY", Some(&url))? | a)
}

/// Why a proxy may be wanted: what goes out to the internet on `platform`. On Android: the program's own update and
/// the agent's two APK files, which the phone step offers to download (`android_setup`), both from GitHub, and the
/// alerts
fn proxy_reason(platform: Platform) -> &'static str {
    match platform {
        Platform::Ios => ictl_l10n::tr!(
            "下载开发者镜像和 WebDriverAgent、登录 Apple ID、发通知都要访问外网；直连访问 GitHub 慢的话可以设代理。",
            "Downloading the developer disk image and WebDriverAgent, signing in to the Apple ID and sending notifications go out to the internet; set a proxy if GitHub is slow to reach directly."
        ),
        Platform::Android => ictl_l10n::tr!(
            "升级本程序（iphone-control update）、下载代理的 APK 文件、发通知都要访问外网；直连访问 GitHub 慢的话可以设代理。",
            "Updating the program (iphone-control update), downloading the agent's APK files and sending notifications go out to the internet; set a proxy if GitHub is slow to reach directly."
        ),
    }
}

async fn wait_daemon(socket: &Path, timeout: Duration) -> bool {
    crate::wait_until(timeout, Duration::from_secs(1), || async { crate::client::snapshot(socket).await.is_ok() }).await
}

/// Makes sure the daemon runs (as a service if the user agrees); `restart` reloads changed settings
async fn daemon(cli: &Cli, restart: bool, platform: Platform) -> anyhow::Result<()> {
    let running = crate::client::snapshot(&cli.socket).await.is_ok();
    match (running, service::find()) {
        (true, Some(s)) if restart => {
            println!(
                "{}",
                ictl_l10n::tr!("  重启守护进程，让新设置生效…", "  Restarting the daemon so the new settings apply…")
            );
            service::restart(&s)?;
            // stopping takes up to half a minute (it ends the phone's sessions first)
            tokio::time::sleep(Duration::from_secs(2)).await;
            if !wait_daemon(&cli.socket, Duration::from_secs(60)).await {
                bail!(
                    "{}",
                    ictl_l10n::tr!(
                        "守护进程 1 分钟内没起来，运行 iphone-control service status 看看",
                        "The daemon didn't come up within a minute; see iphone-control service status"
                    )
                );
            }
        }
        (true, Some(s)) => println!("{}", ictl_l10n::trf!("  在运行：{}", "  Running: {}", s.describe())),
        (true, None) => {
            println!(
                "{}",
                ictl_l10n::tr!(
                    "  守护进程是手动启动的（不是后台服务）。要改成登录后自动启动、崩溃后自动重启的后台服务，先把它停掉（在它的终端里按 Ctrl-C），再运行 iphone-control service install。",
                    "  The daemon was started by hand (not as a service). To run it as a service that starts at login and restarts after a crash, stop it (Ctrl-C in its terminal), then run iphone-control service install."
                )
            );
            if restart {
                println!(
                    "{}",
                    ictl_l10n::tr!("  改过的设置要重启它才生效。", "  Restart it for the changed settings to apply.")
                );
            }
        }
        (false, Some(s)) => {
            println!("{}", ictl_l10n::trf!("  启动 {}…", "  Starting {}…", s.describe()));
            service::start(&s)?;
            if !wait_daemon(&cli.socket, Duration::from_secs(60)).await {
                bail!(
                    "{}",
                    ictl_l10n::tr!(
                        "守护进程 1 分钟内没起来，运行 iphone-control service status 看看",
                        "The daemon didn't come up within a minute; see iphone-control service status"
                    )
                );
            }
            println!("{}", ictl_l10n::tr!("  已启动", "  Started"));
        }
        (false, None) => {
            println!(
                "{}",
                match platform {
                    Platform::Ios => ictl_l10n::tr!(
                        "  守护进程负责和手机保持连接，并在签名过期前自动重签。建议装成后台服务：登录后自动启动，崩溃后自动重启。",
                        "  The daemon keeps the connection to the phone and re-signs before the signature expires. A background service is recommended: it starts at login and restarts after a crash."
                    ),
                    Platform::Android => ictl_l10n::tr!(
                        "  守护进程负责和手机保持连接。建议装成后台服务：登录后自动启动，崩溃后自动重启。",
                        "  The daemon keeps the connection to the phone. A background service is recommended: it starts at login and restarts after a crash."
                    ),
                }
            );
            if ask_yes(ictl_l10n::tr!("  装成后台服务？", "  Set it up as a service?"), true)? {
                let s = service::install()?;
                println!("{}", ictl_l10n::trf!("  已安装并启动：{}", "  Installed and started: {}", s.describe()));
                if !wait_daemon(&cli.socket, Duration::from_secs(60)).await {
                    bail!(
                        "{}",
                        ictl_l10n::tr!(
                            "守护进程 1 分钟内没起来，运行 iphone-control service status 看看",
                            "The daemon didn't come up within a minute; see iphone-control service status"
                        )
                    );
                }
            } else {
                println!(
                    "{}",
                    ictl_l10n::tr!(
                        "  在另一个终端运行 iphone-control daemon，这里会等它起来…",
                        "  Run iphone-control daemon in another terminal; waiting for it…"
                    )
                );
                if !wait_daemon(&cli.socket, Duration::from_secs(600)).await {
                    bail!("{}", ictl_l10n::tr!("10 分钟内没等到守护进程", "The daemon didn't start within 10 minutes"));
                }
            }
        }
    }
    Ok(())
}

async fn reinstall_service(cli: &Cli, platform: Platform) -> anyhow::Result<()> {
    match service::find() {
        Some(s) => {
            println!("{}", ictl_l10n::trf!("后台服务：{}", "Service: {}", s.describe()));
            service::restart(&s)?;
            wait_daemon(&cli.socket, Duration::from_secs(60)).await;
            println!("{}", ictl_l10n::tr!("已重启", "Restarted"));
            Ok(())
        }
        None => daemon(cli, false, platform).await,
    }
}

/// Whether a passcode is saved for the phone this run is about (on Android the one the daemon controls, or the only one adb reaches)
async fn passcode_saved(cli: &Cli, platform: Platform) -> anyhow::Result<bool> {
    match platform {
        Platform::Ios => {
            let cfg = ictl_daemon::Config::from_env(&cli.data_dir);
            let device = crate::client::target_device(&cli.socket, &cli.data_dir, None).await?;
            Ok(cfg.passcode_file_for(&device.udid).is_file())
        }
        Platform::Android => {
            let cfg = ictl_android_daemon::Config::from_env(&cli.data_dir)?;
            let (id, _) = crate::android_target::android_target(&cli.socket, &cfg, None, true).await?;
            Ok(ictl_android_daemon::secrets::Secrets::new(&cfg.root).has_passcode(&id))
        }
    }
}

/// Sets or deletes the passcode of the phone: the same command as `iphone-control passcode set` / `clear`
async fn passcode_action(cli: &Cli, platform: Platform, set: bool) -> anyhow::Result<()> {
    let action = if set {
        crate::PasscodeAction::Set { device: None }
    } else {
        crate::PasscodeAction::Clear { device: None, all: false }
    };
    match platform {
        Platform::Ios => crate::account::passcode_for_ios(&cli.data_dir, &cli.socket, action).await,
        Platform::Android => crate::account::passcode_for_android(&cli.data_dir, &cli.socket, action).await,
    }
}

async fn passcode(cli: &Cli, force: bool, platform: Platform) -> anyhow::Result<()> {
    let set = passcode_saved(cli, platform).await?;
    println!(
        "{}",
        ictl_l10n::tr!(
            "  手机锁屏时，操作前用锁屏密码自动解锁。不设的话，锁屏后要有人手动解锁。",
            "  When the phone is locked, actions unlock it with the passcode first. Without it, someone has to unlock it by hand."
        )
    );
    if platform == Platform::Android {
        println!(
            "{}",
            ictl_l10n::tr!(
                "  Android 只能自动输入 PIN（4 到 16 位数字）；密码或图案锁屏没法自动解锁。",
                "  Android can only enter a PIN (4 to 16 digits); a password or pattern can't be unlocked automatically."
            )
        );
    }
    if set && !force {
        println!("{}", ictl_l10n::tr!("  这台设备已设置", "  Already set for this device"));
        return Ok(());
    }
    let what = if set {
        choose(
            ictl_l10n::tr!("  这台设备已设置自动解锁密码：", "  This device has an auto-unlock passcode:"),
            &[
                ictl_l10n::tr!("保留", "Keep it"),
                ictl_l10n::tr!("重新输入", "Enter it again"),
                ictl_l10n::tr!("删除（关闭自动解锁）", "Delete it (auto-unlock off)"),
            ],
            0,
        )?
    } else if ask_yes(ictl_l10n::tr!("  设置自动解锁？", "  Set up auto-unlock?"), false)? {
        1
    } else {
        0
    };
    match what {
        1 => passcode_action(cli, platform, true).await,
        2 => passcode_action(cli, platform, false).await,
        _ => Ok(()),
    }
}

/// The channel an alert goes to as far as setup offers one: choosing one clears the others (the file can still hold
/// several by hand; the daemon sends to every one filled in). No `Debug`: it holds the Bark key, the Telegram token
/// and the webhook URL, which are never printed
#[derive(Clone, Copy)]
enum Channel<'a> {
    None,
    Bark { key: &'a str, server: &'a str },
    Telegram { token: &'a str, chat: &'a str },
    Slack(&'a str),
}

/// Writes `channel` into `env` and clears the variables of the others (`BARK_SERVER` stays: it is a server, not a
/// channel). Returns whether the file changed
fn apply_channel(env: &mut EnvFile, channel: Channel) -> anyhow::Result<bool> {
    use ictl_daemon::protocol::env::{BARK_KEY, BARK_SERVER, SLACK_WEBHOOK_URL, TG_BOT_TOKEN, TG_CHAT_ID};
    let mut changed = false;
    let (bark, token, chat, slack) = match channel {
        Channel::None => (None, None, None, None),
        Channel::Bark { key, server } => {
            changed |= env.set(BARK_SERVER, Some(server))?;
            (Some(key), None, None, None)
        }
        Channel::Telegram { token, chat } => (None, Some(token), Some(chat), None),
        Channel::Slack(url) => (None, None, None, Some(url)),
    };
    changed |= env.set(BARK_KEY, bark)?;
    changed |= env.set(TG_BOT_TOKEN, token)?;
    changed |= env.set(TG_CHAT_ID, chat)?;
    changed |= env.set(SLACK_WEBHOOK_URL, slack)?;
    Ok(changed)
}

/// Whether `url` can be a Slack Incoming Webhook: `https://hooks.slack.com/…`
fn slack_url_ok(url: &str) -> bool {
    url.trim().strip_prefix("https://hooks.slack.com/").is_some_and(|rest| !rest.is_empty())
}

/// Asks for the Slack webhook URL (hidden, never printed back) until it is one, or the answer is empty. `None`: gave up
fn ask_slack_url() -> anyhow::Result<Option<String>> {
    loop {
        let url = crate::read_secret(ictl_l10n::tr!(
            "  Slack Incoming Webhook 的 URL（输入不显示，直接回车放弃）: ",
            "  Slack Incoming Webhook URL (hidden; Enter to give up): "
        ))?;
        let url = url.trim();
        if url.is_empty() {
            return Ok(None);
        }
        if slack_url_ok(url) {
            return Ok(Some(url.to_string()));
        }
        println!(
            "{}",
            ictl_l10n::tr!(
                "  这不是 Incoming Webhook 的地址：它应该以 https://hooks.slack.com/ 开头",
                "  That is not an Incoming Webhook URL: it must start with https://hooks.slack.com/"
            )
        );
    }
}

/// Asks for a notification channel. Returns whether the file changed, and the settings to test if there are any
fn notifications(
    env: &mut EnvFile,
    force: bool,
    platform: Platform,
) -> anyhow::Result<(bool, Option<ictl_daemon::config::NotifyConfig>)> {
    use ictl_daemon::protocol::env::{BARK_KEY, SLACK_WEBHOOK_URL, TG_BOT_TOKEN, TG_CHAT_ID};
    let bark = env.get(BARK_KEY);
    let tg = env.get(TG_BOT_TOKEN).zip(env.get(TG_CHAT_ID));
    let slack = env.get(SLACK_WEBHOOK_URL);
    println!("{}", notify_intro(platform));
    if !force && (bark.is_some() || tg.is_some() || slack.is_some()) {
        println!("{}", ictl_l10n::tr!("  已配置", "  Already configured"));
        return Ok((false, None));
    }
    let pick = choose(
        ictl_l10n::tr!("  用哪种方式推送？", "  How should alerts reach you?"),
        &[
            ictl_l10n::tr!("不需要", "None"),
            ictl_l10n::tr!("Bark（iPhone 上的 App）", "Bark (an iPhone app)"),
            "Telegram",
            ictl_l10n::tr!("Slack（频道的 Incoming Webhook）", "Slack (a channel's Incoming Webhook)"),
        ],
        if bark.is_some() {
            1
        } else if tg.is_some() {
            2
        } else if slack.is_some() {
            3
        } else {
            0
        },
    )?;
    let changed = match pick {
        1 => {
            let key = crate::read_secret(ictl_l10n::tr!(
                "  Bark 的 key（App 里复制的地址里那一段，输入不显示）: ",
                "  Bark key (the part in the URL the app shows, hidden): "
            ))?;
            if key.is_empty() {
                bail!("{}", ictl_l10n::tr!("没有输入 key", "No key entered"));
            }
            let server = crate::read_line(ictl_l10n::tr!(
                "  Bark 服务器（回车用 https://api.day.app）: ",
                "  Bark server (Enter for https://api.day.app): "
            ))?;
            let server = if server.is_empty() { "https://api.day.app" } else { &server };
            apply_channel(env, Channel::Bark { key: &key, server })?
        }
        2 => {
            let token = crate::read_secret(ictl_l10n::tr!(
                "  机器人 token（@BotFather 给的，输入不显示）: ",
                "  Bot token (from @BotFather, hidden): "
            ))?;
            let chat = crate::read_line(ictl_l10n::tr!(
                "  chat id（给机器人发条消息后，用 @userinfobot 查）: ",
                "  Chat id (message the bot first, then ask @userinfobot): "
            ))?;
            if token.is_empty() || chat.is_empty() {
                bail!("{}", ictl_l10n::tr!("token 和 chat id 都要填", "Both the token and the chat id are needed"));
            }
            apply_channel(env, Channel::Telegram { token: &token, chat: &chat })?
        }
        3 => {
            let Some(url) = ask_slack_url()? else {
                println!("{}", ictl_l10n::tr!("  没有改动", "  Nothing changed"));
                return Ok((false, None));
            };
            apply_channel(env, Channel::Slack(&url))?
        }
        _ => return Ok((apply_channel(env, Channel::None)?, None)),
    };
    if !changed {
        return Ok((false, None));
    }
    Ok((true, Some(ictl_daemon::config::NotifyConfig::from_env(|k| env.get(k)))))
}

/// What the notifications are for, on `platform`
fn notify_intro(platform: Platform) -> &'static str {
    match platform {
        Platform::Ios => ictl_l10n::tr!(
            "  重签失败、Apple ID 会话过期、手机离线、重启后要输密码时推送提醒。",
            "  Alerts when re-signing fails, the Apple ID session expires, the phone goes offline or needs its passcode after a restart."
        ),
        Platform::Android => ictl_l10n::tr!(
            "  手机离线或要授权 adb、自动解锁被停用、agent 反复起不来、守护进程异常重启、任务在等你回答时推送提醒。",
            "  Alerts when the phone goes offline or needs its adb authorization, auto-unlock is turned off, the agent keeps failing to start, the daemon restarts abnormally, or a task is waiting for your answer."
        ),
    }
}

/// The notification step: a channel asked for ([`notifications`]), the daemon restarted when it changed, and a test
/// sent, on either platform
async fn notify_step(cli: &Cli, env: &mut EnvFile, force: bool, platform: Platform) -> anyhow::Result<()> {
    let (changed, test) = notifications(env, force, platform)?;
    if changed {
        env.save()?;
        daemon(cli, true, platform).await?;
    }
    if let Some(t) = test {
        send_test(&t, platform).await;
    }
    Ok(())
}

async fn send_test(cfg: &ictl_daemon::config::NotifyConfig, platform: Platform) {
    let ok = ictl_notify::send(
        cfg,
        crate::status::group(platform),
        ictl_l10n::tr!("[测试] iphone-control 通知已配置", "[test] iphone-control notifications are set up"),
        ictl_l10n::tr!("收到这条说明通知能用。", "If this arrived, notifications work."),
    )
    .await;
    println!(
        "{}",
        if ok > 0 {
            ictl_l10n::tr!("  已发一条测试通知，看看有没有收到", "  Sent a test notification; check that it arrived")
        } else {
            ictl_l10n::tr!(
                "  测试通知没发出去：检查 key、token 或 webhook 地址、代理，之后可以用 iphone-control notify-test 再试",
                "  The test notification wasn't sent: check the key, token or webhook URL and the proxy, then try iphone-control notify-test"
            )
        }
    );
}

/// Registers the MCP server with the AI clients found on PATH
fn register_mcp(cli: &Cli, force: bool) -> anyhow::Result<()> {
    let exe = service::stable_exe()?;
    let socket = cli.socket.to_string_lossy().into_owned();
    let exe = exe.to_string_lossy().into_owned();
    let mut env_args: Vec<String> = vec![format!("{}={}", ictl_l10n::ENV, ictl_l10n::lang().code())];
    if ictl_mcp::dev_tools_enabled() {
        env_args.push("IPHONE_CONTROL_DEV_TOOLS=1".into());
    }
    let server = [exe.as_str(), "--socket", socket.as_str(), "mcp", "--local"];
    let mut any = false;
    for backend in crate::agent::Backend::ALL {
        let Some(program) = backend.find() else { continue };
        any = true;
        let name = backend.name();
        let registered = registered(backend);
        if registered && !force {
            println!("{}", ictl_l10n::trf!("  {name}：已注册", "  {name}: already registered"));
            continue;
        }
        if !ask_yes(&ictl_l10n::trf!("  注册到 {name}？", "  Register with {name}?"), true)? {
            continue;
        }
        let mut cmd = std::process::Command::new(&program);
        match backend {
            crate::agent::Backend::Claude => {
                let _ = std::process::Command::new(&program)
                    .args(["mcp", "remove", "iphone", "-s", "user"])
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status();
                cmd.args(["mcp", "add", "iphone", "-s", "user"]);
                for e in &env_args {
                    cmd.args(["-e", e]);
                }
            }
            crate::agent::Backend::Codex => {
                let _ = std::process::Command::new(&program)
                    .args(["mcp", "remove", "iphone"])
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status();
                cmd.args(["mcp", "add", "iphone"]);
                for e in &env_args {
                    cmd.args(["--env", e]);
                }
            }
        }
        cmd.arg("--").args(server).stdout(std::process::Stdio::null());
        match cmd.status() {
            Ok(s) if s.success() => println!(
                "{}",
                ictl_l10n::trf!(
                    "  已注册到 {name}，新开的会话里可以用",
                    "  Registered with {name}; available in new sessions"
                )
            ),
            _ => println!(
                "{}",
                ictl_l10n::trf!(
                    "  注册到 {name} 失败，可以手动运行：iphone-control mcp-config",
                    "  Registering with {name} failed; do it by hand: iphone-control mcp-config"
                )
            ),
        }
    }
    if !any {
        println!(
            "{}",
            ictl_l10n::trf!(
                "  这台机器上没找到 Claude Code 或 Codex。装好后运行 iphone-control setup --reconfigure 选「注册 MCP」；其他 MCP 客户端用这条命令注册：\n  {}",
                "  Neither Claude Code nor Codex was found. Once one is installed, run iphone-control setup --reconfigure and pick MCP registration; for other MCP clients the server command is:\n  {}",
                format_manual_mcp_command(&server)
            )
        );
    }
    Ok(())
}

fn format_manual_mcp_command(server: &[&str]) -> String {
    server.iter().map(|s| crate::shell_quote(s)).collect::<Vec<_>>().join(" ")
}

/// Whether the client already has an `iphone` server: read from its config file, since asking the CLI also
/// connects to every server and takes seconds
fn registered(backend: crate::agent::Backend) -> bool {
    let home = envfile::home();
    match backend {
        crate::agent::Backend::Claude => std::fs::read_to_string(home.join(".claude.json"))
            .ok()
            .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
            .is_some_and(|v| v["mcpServers"]["iphone"].is_object()),
        crate::agent::Backend::Codex => {
            let dir = std::env::var_os("CODEX_HOME").map(PathBuf::from).unwrap_or_else(|| home.join(".codex"));
            std::fs::read_to_string(dir.join("config.toml"))
                .is_ok_and(|t| t.lines().any(|l| l.trim() == "[mcp_servers.iphone]"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[test]
    fn wifi_prompt_is_for_the_usb_target_only() {
        let mut snap: ictl_daemon::core::Snapshot = serde_json::from_value(serde_json::json!({
            "state":{"state":"ready"}, "device":{"udid":"A","name":"","product_type":"","product_version":"27.0"},
            "link":"usb", "native":true, "persisted":{}, "auto_unlock":false, "unlock_disabled":false,
            "notify_configured":false, "log_tail":[]
        }))
        .unwrap();
        assert!(should_offer_wifi(&snap, "a"));
        assert!(!should_offer_wifi(&snap, "B"));
        // a WDA device as well
        snap.native = false;
        assert!(should_offer_wifi(&snap, "A"));
        // older than iOS 17: no CoreDevice tunnel, `wifi on` would refuse it
        snap.device.as_mut().unwrap().product_version = "16.7".into();
        assert!(!should_offer_wifi(&snap, "A"));
        snap.device.as_mut().unwrap().product_version = "26.7".into();
        assert!(should_offer_wifi(&snap, "A"));
        snap.link = Some(ictl_device::Link::Wifi);
        assert!(!should_offer_wifi(&snap, "A"));
        snap.link = Some(ictl_device::Link::Usb);
        snap.persisted.wifi_udids.insert("A".into());
        assert!(!should_offer_wifi(&snap, "A"));
    }

    #[tokio::test]
    async fn optional_wifi_failure_allows_setup_to_finish() {
        let tmp = tempfile::tempdir().unwrap();
        let socket = tmp.path().join("absent.sock");
        let cli = Cli::parse_from(["iphone-control", "--socket", socket.to_str().unwrap(), "setup"]);
        offer_wifi(&cli, "test-phone".to_owned()).await.unwrap();
    }

    fn env_in(dir: &tempfile::TempDir) -> EnvFile {
        EnvFile::open(&dir.path().join("env")).unwrap()
    }

    /// Android is written as `ICTL_PLATFORM=android`; iOS clears the key and, for a file that never had one, changes
    /// nothing at all
    #[test]
    fn the_platform_question_writes_android_and_clears_ios() {
        const KEY: &str = ictl_daemon::protocol::env::PLATFORM;
        let dir = tempfile::tempdir().unwrap();
        let mut env = env_in(&dir);
        assert!(set_platform(&mut env, Platform::Android).unwrap());
        assert_eq!(env.get(KEY).as_deref(), Some("android"));
        assert!(!set_platform(&mut env, Platform::Android).unwrap(), "the same answer changes nothing");
        env.save().unwrap();
        assert_eq!(env_in(&dir).get(KEY).as_deref(), Some("android"));
        assert!(set_platform(&mut env, Platform::Ios).unwrap());
        assert_eq!(env.get(KEY), None);
        env.save().unwrap();
        assert_eq!(env_in(&dir).get(KEY), None);
        assert_eq!(Platform::from_setting(env_in(&dir).get(KEY).as_deref()), Ok(Platform::Ios));
        // a file that never named a platform stays byte for byte as it was
        let other = tempfile::tempdir().unwrap();
        let mut fresh = env_in(&other);
        assert!(!set_platform(&mut fresh, Platform::Ios).unwrap());
        fresh.save().unwrap();
        let blank = tempfile::tempdir().unwrap();
        env_in(&blank).save().unwrap();
        assert_eq!(std::fs::read(other.path().join("env")).unwrap(), std::fs::read(blank.path().join("env")).unwrap());
    }

    /// Plain `setup` asks on either platform, with the one in use offered first; the answer is what the rest of the
    /// run goes by (an Android machine that chooses iPhone gets the iOS steps, passcode included)
    #[test]
    fn the_platform_question_is_asked_on_both_platforms_and_its_answer_holds() {
        const KEY: &str = ictl_daemon::protocol::env::PLATFORM;
        for (current, offered) in [(Platform::Ios, 0), (Platform::Android, 1)] {
            for (answer, chosen) in [(0, Platform::Ios), (1, Platform::Android)] {
                let dir = tempfile::tempdir().unwrap();
                let mut env = env_in(&dir);
                set_platform(&mut env, current).unwrap();
                let mut default = None;
                let (platform, changed) = platform_step_with(&mut env, current, |d| {
                    default = Some(d);
                    Ok(answer)
                })
                .unwrap();
                assert_eq!(
                    (default, platform, changed),
                    (Some(offered), chosen, chosen != current),
                    "{current} {answer}"
                );
                assert_eq!(env.get(KEY).as_deref(), (chosen == Platform::Android).then_some("android"));
            }
        }
        // Android to iPhone: the steps that follow are the iOS ones, the passcode among them, and the passcode step
        // is not stopped by the platform the run began with
        let dir = tempfile::tempdir().unwrap();
        let mut env = env_in(&dir);
        set_platform(&mut env, Platform::Android).unwrap();
        let (platform, _) = platform_step_with(&mut env, Platform::Android, |_| Ok(0)).unwrap();
        assert!(full_steps(platform).contains(&Step::Passcode));
        // and `passcode` is not an iOS-only command: on an Android machine it is accepted (for the Android phone)
        use clap::Parser;
        let passcode = crate::Cli::try_parse_from(["iphone-control", "passcode", "clear", "--all"]).unwrap();
        assert_eq!(crate::ios_only_name(passcode.command.as_ref()), None);
        // a question that is cancelled answers nothing and writes nothing
        let before = env.get(KEY);
        let cancelled = platform_step_with(&mut env, Platform::Ios, |_| Err(terminal::Cancelled::Escape.into()));
        assert!(cancelled.unwrap_err().is::<terminal::Cancelled>());
        assert_eq!(env.get(KEY), before);
    }

    /// The iOS setup is what it was after the platform question: the same steps in the same order with the same
    /// headings, and the same `--reconfigure` menu
    #[test]
    fn ios_setup_steps_are_unchanged() {
        let headings: Vec<_> = full_steps(Platform::Ios).into_iter().map(Step::heading).collect();
        assert_eq!(
            headings,
            [
                ("语言 / Language", "Language / 语言"),
                ("代理", "Proxy"),
                ("后台服务", "Background service"),
                ("手机", "Phone"),
                ("自动解锁（可选）", "Auto-unlock (optional)"),
                ("通知（可选）", "Notifications (optional)"),
                ("注册 MCP", "MCP registration"),
            ]
        );
        let menu = |lang| ictl_l10n::with_lang(lang, || reconfigure_items(Platform::Ios));
        let en: Vec<_> = menu(Lang::En).into_iter().map(|(_, label)| label).collect();
        assert_eq!(
            en,
            [
                "All of it",
                "Language",
                "Proxy",
                "Background service",
                "Apple ID (sign in again and re-sign WDA)",
                "Phone (pairing, Developer Mode, WDA)",
                "Auto-unlock passcode",
                "Notifications",
                "MCP registration (Claude Code, Codex)",
            ]
        );
        let zh: Vec<_> = menu(Lang::Zh).into_iter().map(|(_, label)| label).collect();
        assert_eq!(
            zh,
            [
                "全部重新走一遍",
                "语言",
                "代理",
                "后台服务",
                "Apple ID（重新登录并重签 WDA）",
                "手机（配对、开发者模式、安装 WDA）",
                "自动解锁密码",
                "通知",
                "注册 MCP（Claude Code、Codex）",
            ]
        );
        let items: Vec<_> = menu(Lang::En).into_iter().map(|(item, _)| item).collect();
        assert_eq!(
            items,
            [
                Item::All,
                Item::Language,
                Item::Proxy,
                Item::Service,
                Item::AppleId,
                Item::Phone,
                Item::Passcode,
                Item::Notify,
                Item::Mcp
            ]
        );
    }

    #[test]
    fn android_setup_has_no_apple_step() {
        assert_eq!(
            full_steps(Platform::Android),
            [Step::Language, Step::Proxy, Step::Service, Step::Phone, Step::Passcode, Step::Notify, Step::Mcp]
        );
        let items = reconfigure_items(Platform::Android);
        assert_eq!(
            items.iter().map(|(item, _)| *item).collect::<Vec<_>>(),
            [
                Item::All,
                Item::Language,
                Item::Proxy,
                Item::Service,
                Item::Phone,
                Item::Passcode,
                Item::Notify,
                Item::Mcp
            ]
        );
        for lang in [Lang::En, Lang::Zh] {
            ictl_l10n::with_lang(lang, || {
                for (_, label) in reconfigure_items(Platform::Android) {
                    for word in ["Apple", "WDA", "Developer Mode"] {
                        assert!(!label.contains(word), "{label}");
                    }
                }
            });
        }
    }

    #[test]
    fn android_setup_has_the_notify_step() {
        assert!(full_steps(Platform::Android).contains(&Step::Notify));
        assert!(reconfigure_items(Platform::Android).iter().any(|(item, _)| *item == Item::Notify));
        // the six groups of alerts, each named
        for (lang, words) in [
            (Lang::En, ["offline", "adb authorization", "auto-unlock", "agent", "daemon restarts", "task"]),
            (Lang::Zh, ["离线", "授权 adb", "自动解锁", "agent", "异常重启", "任务"]),
        ] {
            ictl_l10n::with_lang(lang, || {
                let intro = notify_intro(Platform::Android);
                for word in words {
                    assert!(intro.contains(word), "{lang:?} {word}: {intro}");
                }
            });
        }
    }

    #[test]
    fn slack_url_must_be_a_hooks_url() {
        assert!(slack_url_ok("https://hooks.slack.com/services/T000/B000/XXXX"));
        assert!(slack_url_ok("  https://hooks.slack.com/services/T000/B000/XXXX \n"));
        for bad in [
            "",
            "   ",
            "http://hooks.slack.com/services/T000/B000/XXXX",
            "https://example.com/services/T000/B000/XXXX",
            "https://hooks.slack.com.example.com/services/T000/B000/XXXX",
            "hooks.slack.com/services/T000/B000/XXXX",
        ] {
            assert!(!slack_url_ok(bad), "{bad:?}");
        }
    }

    #[test]
    fn choosing_slack_clears_other_channels() {
        use ictl_daemon::protocol::env as v;
        let tmp = tempfile::tempdir().unwrap();
        let mut env = EnvFile::open(&tmp.path().join("env")).unwrap();
        let all = [v::TG_BOT_TOKEN, v::TG_CHAT_ID, v::BARK_KEY, v::SLACK_WEBHOOK_URL];
        let set = |env: &EnvFile| all.map(|k| env.get(k).is_some());
        let url = "https://hooks.slack.com/services/T000/B000/XXXX";

        env.set(v::BARK_KEY, Some("k")).unwrap();
        env.set(v::BARK_SERVER, Some("https://bark.example")).unwrap();
        env.set(v::TG_BOT_TOKEN, Some("t")).unwrap();
        env.set(v::TG_CHAT_ID, Some("1")).unwrap();
        assert!(apply_channel(&mut env, Channel::Slack(url)).unwrap());
        assert_eq!(set(&env), [false, false, false, true]);
        assert_eq!(env.get(v::SLACK_WEBHOOK_URL).as_deref(), Some(url));
        // the same choice again changes nothing
        assert!(!apply_channel(&mut env, Channel::Slack(url)).unwrap());

        // each of the others clears Slack
        assert!(apply_channel(&mut env, Channel::Bark { key: "k", server: "https://api.day.app" }).unwrap());
        assert_eq!(set(&env), [false, false, true, false]);
        assert!(apply_channel(&mut env, Channel::Telegram { token: "t", chat: "1" }).unwrap());
        assert_eq!(set(&env), [true, true, false, false]);
        assert!(apply_channel(&mut env, Channel::Slack(url)).unwrap());
        assert!(apply_channel(&mut env, Channel::None).unwrap());
        assert_eq!(set(&env), [false, false, false, false]);
        assert!(!apply_channel(&mut env, Channel::None).unwrap());
    }

    #[test]
    fn android_steps_include_passcode() {
        let steps = full_steps(Platform::Android);
        let phone = steps.iter().position(|s| *s == Step::Phone).unwrap();
        let passcode = steps.iter().position(|s| *s == Step::Passcode).expect("a passcode step");
        assert_eq!(passcode, phone + 1);
    }

    #[test]
    fn android_reconfigure_offers_passcode() {
        let labels = |lang| {
            ictl_l10n::with_lang(lang, || {
                reconfigure_items(Platform::Android)
                    .into_iter()
                    .filter(|(item, _)| *item == Item::Passcode)
                    .map(|(_, label)| label)
                    .collect::<Vec<_>>()
            })
        };
        assert_eq!(labels(Lang::En), ["Auto-unlock passcode"]);
        assert_eq!(labels(Lang::Zh), ["自动解锁密码"]);
    }

    /// The Android setup promises only what the Android daemon does: its alerts, named without the iPhone's words
    /// (no Bark "iPhone app", no signing); the proxy is for what goes out on Android (the program's updates, the
    /// agent's APK files and the alerts); and the hint once set up points to `doctor` for troubleshooting, as iOS's
    /// does
    #[test]
    fn android_setup_text_promises_only_what_android_does() {
        for lang in [Lang::En, Lang::Zh] {
            ictl_l10n::with_lang(lang, || {
                let notify = notify_intro(Platform::Android);
                let proxy = proxy_reason(Platform::Android);
                let hint = closing_hint(Platform::Android);
                for text in [notify, proxy, hint] {
                    for word in ["Bark", "iPhone", "Android agent"] {
                        assert!(!text.contains(word), "{lang:?} {word}: {text}");
                    }
                }
                assert!(proxy.contains("iphone-control update") && proxy.contains("GitHub"), "{proxy}");
                assert!(proxy.contains("APK"), "{proxy}");
                assert!(hint.contains("iphone-control doctor"), "{hint}");
            });
        }
        let en = |f: fn(Platform) -> &'static str| ictl_l10n::with_lang(Lang::En, || f(Platform::Android));
        assert_eq!(
            en(notify_intro),
            "  Alerts when the phone goes offline or needs its adb authorization, auto-unlock is turned off, the agent keeps failing to start, the daemon restarts abnormally, or a task is waiting for your answer."
        );
        assert_eq!(
            en(proxy_reason),
            "Updating the program (iphone-control update), downloading the agent's APK files and sending notifications go out to the internet; set a proxy if GitHub is slow to reach directly."
        );
        assert_eq!(
            en(closing_hint),
            "Control page: iphone-control viewer · Troubleshoot: iphone-control doctor · Change settings: iphone-control setup --reconfigure"
        );
        let zh = |f: fn(Platform) -> &'static str| ictl_l10n::with_lang(Lang::Zh, || f(Platform::Android));
        assert_eq!(
            zh(notify_intro),
            "  手机离线或要授权 adb、自动解锁被停用、agent 反复起不来、守护进程异常重启、任务在等你回答时推送提醒。"
        );
        assert_eq!(
            zh(proxy_reason),
            "升级本程序（iphone-control update）、下载代理的 APK 文件、发通知都要访问外网；直连访问 GitHub 慢的话可以设代理。"
        );
        assert_eq!(
            zh(closing_hint),
            "浏览器控制台：iphone-control viewer · 排查问题：iphone-control doctor · 改设置：iphone-control setup --reconfigure"
        );
        for text in [en(notify_intro), en(proxy_reason), en(closing_hint)] {
            assert!(
                !text.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c) || "（），：；。".contains(c)),
                "{text}"
            );
        }
    }

    /// The iOS setup's words are what they were
    #[test]
    fn ios_setup_text_is_unchanged() {
        let ios = |lang, f: fn(Platform) -> &'static str| ictl_l10n::with_lang(lang, || f(Platform::Ios));
        assert_eq!(
            ios(Lang::En, notify_intro),
            "  Alerts when re-signing fails, the Apple ID session expires, the phone goes offline or needs its passcode after a restart."
        );
        assert_eq!(ios(Lang::Zh, notify_intro), "  重签失败、Apple ID 会话过期、手机离线、重启后要输密码时推送提醒。");
        assert_eq!(
            ios(Lang::En, proxy_reason),
            "Downloading the developer disk image and WebDriverAgent, signing in to the Apple ID and sending notifications go out to the internet; set a proxy if GitHub is slow to reach directly."
        );
        assert_eq!(
            ios(Lang::Zh, proxy_reason),
            "下载开发者镜像和 WebDriverAgent、登录 Apple ID、发通知都要访问外网；直连访问 GitHub 慢的话可以设代理。"
        );
        assert_eq!(
            ios(Lang::En, closing_hint),
            "Control page: iphone-control viewer · Troubleshoot: iphone-control doctor · Change settings: iphone-control setup --reconfigure"
        );
        assert_eq!(
            ios(Lang::Zh, closing_hint),
            "浏览器控制台：iphone-control viewer · 排查问题：iphone-control doctor · 改设置：iphone-control setup --reconfigure"
        );
    }

    #[test]
    fn manual_mcp_command_shell_quotes_paths_with_spaces_and_quotes() {
        let cmd = format_manual_mcp_command(&[
            "/Users/My Name/bin/iphone-control",
            "--socket",
            "/tmp/a'b/daemon.sock",
            "mcp",
            "--local",
        ]);
        assert_eq!(cmd, "'/Users/My Name/bin/iphone-control' --socket '/tmp/a'\\''b/daemon.sock' mcp --local");
    }
}
