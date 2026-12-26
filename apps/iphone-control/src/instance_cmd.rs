//! `instance add / list / remove / check`: named instances, one daemon per device (docs/dev/multi-instance-plan.md
//! 4.4, 5.1, 5.2).
//!
//! Everything that changes the registry or the services takes `registry.lock` (in the registry directory) first, then
//! the maintenance lock's shared lease: never during an update. The daemons never take `registry.lock`; while it is
//! held only `Request::Daemon` and `PinCurrent` are sent to them.
//!
//! `add` goes: confirm what the default instance controls (outside the locks) → the locks, and the same read again →
//! the checks (name, device, port, the data root, the anisette state's origin) → a reservation (`<n>.pending`, which
//! the default instance already keeps clear of) → the default instance pinned to the device it has, by compare-and-
//! set against what was confirmed → `<n>.env` written, the reservation gone → the services started and checked, or
//! stopped and the registration removed again.
//!
//! A named Android instance (`add --platform android`, docs/superpowers/specs/2026-12-19-android-support-design.md
//! 5.1) is registered in the Android registry beside the iOS one ([`android_registry_dir`]), under the same
//! `registry.lock` (the iOS registry's). Names, devices and ports are unique across both. Its device is checked
//! through adb; the default instance is pinned only when it is iOS and so is the new one.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, bail, ensure};
use ictl_daemon::instance::{self, Managed, Pending, Registered};
use ictl_daemon::protocol::platform::{ANDROID_REGISTRY, Platform, android_registry_dir};
use ictl_daemon::protocol::{DaemonSnapshot, FileLock, Request, Response};

use crate::client::{ask, snapshot};

/// The first port tried for a new instance's control page (the default instance's is 8200)
const FIRST_PORT: u16 = 8201;
/// How long a new instance's daemon and viewer get to come up
const START_WAIT: Duration = Duration::from_secs(60);
/// How long `registry.lock` is waited for
const LOCK_WAIT: Duration = Duration::from_secs(10);

#[derive(clap::Subcommand)]
pub enum InstanceAction {
    #[command(about = ictl_l10n::tr!("添加一个命名实例：给它一台设备、一个控制台端口，装好它的服务并启动。默认实例会固定在它正在控制的那台", "Add a named instance: give it a device and a control page port, set up its services and start them. The default instance is pinned to the device it controls now"))]
    Add {
        name: String,
        #[arg(long, value_name = "UDID", required_unless_present = "resume")]
        device: Option<String>,
        #[arg(long, help = ictl_l10n::tr!("控制台端口；不给就从 8201 起找一个空的", "The control page's port; the first free one from 8201 if not given"))]
        port: Option<u16>,
        #[arg(long, help = ictl_l10n::tr!("设备现在没接在 USB 上也登记（服务起来后等它接上）", "Register even if the device isn't on USB now (the service waits for it)"))]
        force: bool,
        #[arg(short, long, help = ictl_l10n::tr!("不询问", "Don't ask"))]
        yes: bool,
        #[arg(long, help = ictl_l10n::tr!("继续一次中断的 instance add（只剩 <名字>.pending 时）", "Go on with an instance add that was interrupted (only <name>.pending is left)"))]
        resume: bool,
        #[arg(long, value_enum, help = ictl_l10n::tr!("实例的平台：ios（默认）或 android", "The instance's platform: ios (the default) or android"))]
        platform: Option<PlatformArg>,
    },
    #[command(about = ictl_l10n::tr!("列出实例：进程能不能连上、有没有拿到设备、设备是否就绪", "List the instances: whether the process answers, holds its device, and the device is ready"))]
    List,
    #[command(about = ictl_l10n::tr!("停掉并移除一个命名实例的服务和登记（确认停下才删）；--purge 连它的数据目录一起删", "Stop and remove a named instance's services and registration (removed once confirmed stopped); --purge also deletes its data directory"))]
    Remove {
        name: String,
        #[arg(long)]
        purge: bool,
    },
    /// For the services: whether the registration can be started (exit 0), without changing anything
    #[command(hide = true)]
    Check { name: String },
}

/// `instance add --platform`
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum PlatformArg {
    Ios,
    Android,
}

impl From<PlatformArg> for Platform {
    fn from(p: PlatformArg) -> Self {
        match p {
            PlatformArg::Ios => Platform::Ios,
            PlatformArg::Android => Platform::Android,
        }
    }
}

pub async fn run(default_socket: &Path, named: Option<&str>, action: InstanceAction) -> anyhow::Result<()> {
    if let (Some(n), false) = (named, matches!(action, InstanceAction::Check { .. } | InstanceAction::List)) {
        bail!(
            "{}",
            ictl_l10n::trf!(
                "instance 命令在默认实例上运行，不带 --instance（现在是 {n}）",
                "The instance commands run on the default instance, without --instance (it is {n} now)"
            )
        );
    }
    // run as a named instance (`--instance n status --all`), the socket given is that one's
    let default_socket = match named {
        Some(_) => ictl_daemon::protocol::default_socket(),
        None => default_socket.to_owned(),
    };
    let default_socket = default_socket.as_path();
    match action {
        InstanceAction::Add { name, device, port, force, yes, resume, platform } => {
            add(default_socket, &name, device.as_deref(), port, force, yes, resume, platform).await
        }
        InstanceAction::List => list(default_socket).await,
        InstanceAction::Remove { name, purge } => remove(&name, purge).await,
        InstanceAction::Check { name } => check(&name),
    }
}

/// `instance check <n>`: the registration is there, whole, in a format this program knows. Read only, also during
/// an update. Exit code 1 otherwise (systemd's `ExecCondition` then skips the unit)
fn check(name: &str) -> anyhow::Result<()> {
    let registry = instance::registry_dir()?;
    if let Err(e) = check_registered(&registry, name) {
        eprintln!("{e}");
        std::process::exit(1)
    }
    Ok(())
}

/// What `instance check` says of `name`: registered, on either platform (the iOS registry `ios_registry` or the
/// Android one beside it), or why not
fn check_registered(ios_registry: &Path, name: &str) -> Result<(), String> {
    match instance::find(ios_registry, name) {
        Ok(Some(_)) if instance::valid_name(name) => Ok(()),
        Ok(_) => Err(ictl_l10n::trf!(
            "实例 {name} 没有登记（或还在添加中）",
            "The instance {name} isn't registered (or is still being added)"
        )),
        // names the file it is about
        Err(e) => Err(e.to_string()),
    }
}

/// The registry an instance of `platform` is registered in: the iOS registry `ios_registry`, or the Android one
/// beside it. Also the registry a default daemon of `platform` reads
fn registry_for(platform: Platform, ios_registry: &Path) -> PathBuf {
    match platform {
        Platform::Ios => ios_registry.to_owned(),
        Platform::Android => android_registry_dir(ios_registry),
    }
}

/// The registrations and reservations of both registries, each with its platform, by name
#[allow(clippy::type_complexity)]
fn scan_both(ios_registry: &Path) -> std::io::Result<(Vec<(Platform, Registered)>, Vec<(Platform, Pending)>)> {
    let (mut registered, mut pending) = (Vec::new(), Vec::new());
    for platform in [Platform::Ios, Platform::Android] {
        let scan = instance::scan(&registry_for(platform, ios_registry))?;
        registered.extend(scan.registered.into_iter().map(|r| (platform, r)));
        pending.extend(scan.pending.into_iter().map(|p| (platform, p)));
    }
    registered.sort_by(|a, b| a.1.name.cmp(&b.1.name));
    pending.sort_by(|a, b| a.1.name.cmp(&b.1.name));
    Ok((registered, pending))
}

/// Whether another named instance than the one being added or removed is registered, on either platform: the
/// services' shared units stay then. Not known: some are taken to be
fn others_left(ios_registry: &Path) -> bool {
    scan_both(ios_registry).map(|(r, _)| r.len() > 1).unwrap_or(true)
}

/// `registry.lock`, waited for a while
fn lock_registry(dir: &Path) -> anyhow::Result<FileLock> {
    instance::lock_registry(dir, LOCK_WAIT).map_err(|e| {
        if e.kind() == std::io::ErrorKind::WouldBlock {
            anyhow::anyhow!(
                "{}",
                ictl_l10n::tr!(
                    "另一个 instance 命令或升级正在改登记，稍后再试",
                    "Another instance command or an update is changing the registry; try again shortly"
                )
            )
        } else {
            e.into()
        }
    })
}

/// What the default instance reports, for `add` to confirm and compare-and-set against
#[derive(Debug, Clone, PartialEq, Eq)]
struct DefaultState {
    /// Which daemon it is
    platform: Platform,
    /// The device it controls, or else has selected
    current: Option<String>,
    token: String,
    data_dir: PathBuf,
    /// The registry it reads
    registry: PathBuf,
}

async fn default_state(socket: &Path) -> anyhow::Result<DefaultState> {
    let s = snapshot(socket).await?;
    let platform = s.platform();
    let id = s.instance.context(ictl_l10n::tr!(
        "默认实例的守护进程是旧版本，不支持命名实例：先升级并重启它",
        "The default instance's daemon is an older version without named instances: update and restart it first"
    ))?;
    ensure!(
        id.name == instance::DEFAULT,
        "{}",
        ictl_l10n::trf!(
            "{} 上的是实例 {}，不是默认实例",
            "{} is the instance {}, not the default one",
            socket.display(),
            id.name
        )
    );
    Ok(DefaultState {
        platform,
        current: s.device.map(|d| d.udid).or(s.pinned),
        token: format!("{}:{}", id.boot_id, id.selection_generation),
        data_dir: id.data_dir,
        registry: id.registry,
    })
}

fn same_dir(a: &Path, b: &Path) -> bool {
    let canon = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    canon(a) == canon(b)
}

/// With named instances every process must find the same registry and data root (docs/dev/multi-instance-plan.md
/// 3.2, 10.5): the settings directory the services see (`~/.config`, no `XDG_CONFIG_HOME` there), the data directory
/// as worked out here, the host directory of the maintenance lock, and the one the default daemon really uses
fn check_root(reported: &Path) -> anyhow::Result<PathBuf> {
    let home = crate::envfile::home();
    let config = instance::config_dir();
    ensure!(
        same_dir(&config, &home.join(".config/iphone-control")),
        "{}",
        ictl_l10n::trf!(
            "设置目录是 {}（XDG_CONFIG_HOME）：有命名实例时要用 ~/.config/iphone-control，后台服务只认它",
            "The settings directory is {} (XDG_CONFIG_HOME): with named instances it must be ~/.config/iphone-control, the only one the services see",
            config.display()
        )
    );
    let mine = ictl_daemon::protocol::default_data_dir();
    let host = ictl_daemon::maintenance::host_dir()?;
    for (what, dir) in [
        (ictl_l10n::tr!("维护锁的目录", "the maintenance lock's directory"), &host),
        (
            ictl_l10n::tr!("默认守护进程在用的数据目录", "the data directory the default daemon uses"),
            &reported.to_owned(),
        ),
    ] {
        ensure!(
            same_dir(&mine, dir),
            "{}",
            ictl_l10n::trf!(
                "数据目录 {} 和{what} {} 不是同一个（XDG_DATA_HOME 或 ICTL_DATA_DIR 改过）：有命名实例时不支持别的数据目录",
                "The data directory {} isn't {what} {} (XDG_DATA_HOME or ICTL_DATA_DIR was changed): with named instances no other data directory is supported",
                mine.display(),
                dir.display()
            )
        );
    }
    Ok(mine)
}

/// The anisette state is used by every instance once there are several: one of unknown origin first confirmed or
/// provisioned again (docs/dev/multi-instance-plan.md 4.2, 10.4)
fn check_anisette(root: &Path) -> anyhow::Result<()> {
    use ictl_sign::account::OriginCheck;
    match ictl_daemon::Config::from_env(root).account().anisette_origin() {
        Ok(OriginCheck::Fresh | OriginCheck::Known) => Ok(()),
        Ok(OriginCheck::Unknown) => bail!(
            "{}",
            ictl_l10n::tr!(
                "账号的 anisette 状态是旧版本生成的，不知道来自哪个地址：先运行 iphone-control login --reprovision-anisette（确知就是现在配置的地址生成的，也可以 --confirm-anisette-origin）",
                "The account's anisette state was made by an older version, from an address not recorded: run iphone-control login --reprovision-anisette first (or --confirm-anisette-origin if you know it came from the address configured now)"
            )
        ),
        Ok(OriginCheck::Mismatch { recorded, configured }) => bail!(
            "{}",
            ictl_l10n::trf!(
                "账号的 anisette 状态来自 {recorded}，现在配置的是 {configured}：先改回去，或者 login --reprovision-anisette",
                "The account's anisette state came from {recorded}, the address configured now is {configured}: change it back, or run login --reprovision-anisette"
            )
        ),
        Err(e) => Err(e.into()),
    }
}

fn port_free(port: u16) -> bool {
    std::net::TcpListener::bind(("127.0.0.1", port)).is_ok()
}

/// The default instance's control page port, as its settings say
fn default_port() -> u16 {
    std::env::var(ictl_daemon::protocol::env::VIEWER_PORT).ok().and_then(|p| p.parse().ok()).unwrap_or(8200)
}

/// What `add` does with the default instance
#[derive(Debug, Clone, PartialEq, Eq)]
enum DefaultPlan {
    /// Pinned to the device it has (`current`): iOS, beside a new iOS instance
    Pin { current: String },
    /// Left as it is: of the other platform (it never uses the new instance's registry), or Android, which only
    /// mustn't control the new instance's device
    Leave,
}

/// What `add` of an instance of `new` on `udid` does with the default instance as `default` reports it, or why it
/// doesn't go on
fn default_plan(new: Platform, udid: &str, default: &DefaultState) -> anyhow::Result<DefaultPlan> {
    if default.platform != new {
        return Ok(DefaultPlan::Leave);
    }
    match (&default.current, new) {
        (Some(c), _) if c.eq_ignore_ascii_case(udid) => bail!(
            "{}",
            ictl_l10n::trf!(
                "默认实例正在控制 {udid}：先用 iphone-control select 让它控制另一台，再把这台给新实例",
                "The default instance controls {udid}: have it control another device first (iphone-control select), then give this one to the new instance"
            )
        ),
        (Some(c), Platform::Ios) => Ok(DefaultPlan::Pin { current: c.clone() }),
        (None, Platform::Ios) => bail!(
            "{}",
            ictl_l10n::tr!(
                "默认实例现在没在控制设备，也没选定：先用 iphone-control select 给它选一台（有命名实例时它只控制选定的）",
                "The default instance controls no device and has none selected: select one for it first (iphone-control select; beside named instances it controls only the one selected)"
            )
        ),
        (_, Platform::Android) => Ok(DefaultPlan::Leave),
    }
}

/// The checks of the registries for adding `name` on `udid`, an instance of `platform` (`resume`: going on with its
/// reservation): the name is free on both platforms, the device isn't another instance's on either. Returns the
/// ports the instances of both have, or will have
fn registry_checks(
    ios_registry: &Path,
    platform: Platform,
    name: &str,
    udid: &str,
    resume: bool,
) -> anyhow::Result<Vec<u16>> {
    let (registered, pending) = scan_both(ios_registry)?;
    let elsewhere = pending.iter().any(|(p, x)| *p != platform && x.name == name);
    if elsewhere || registered.iter().any(|(_, r)| r.name == name) {
        bail!("{}", ictl_l10n::trf!("已经有实例 {name}", "There is an instance {name} already"));
    }
    let own = |p: Platform, x: &Pending| p == platform && x.name == name;
    if !resume && pending.iter().any(|(p, x)| own(*p, x)) {
        bail!(
            "{}",
            ictl_l10n::trf!(
                "{name} 有一次没做完的添加：instance add --resume {name} 继续，或 instance remove {name} 清掉",
                "{name} has an add that didn't finish: continue it with instance add --resume {name}, or clear it with instance remove {name}"
            )
        );
    }
    let by = registered
        .iter()
        .find(|(_, r)| r.managed.udid.eq_ignore_ascii_case(udid))
        .map(|(_, r)| r.name.as_str())
        .or_else(|| {
            pending.iter().find(|(p, x)| !own(*p, x) && x.udid.eq_ignore_ascii_case(udid)).map(|(_, x)| x.name.as_str())
        });
    if let Some(by) = by {
        bail!("{}", ictl_l10n::trf!("{udid} 已经给了实例 {by}", "{udid} belongs to the instance {by} already"));
    }
    let mut ports: Vec<u16> = registered
        .iter()
        .map(|(_, r)| r.managed.port)
        .chain(pending.iter().filter(|(p, x)| !own(*p, x)).map(|(_, x)| x.port))
        .collect();
    ports.sort_unstable();
    ports.dedup();
    Ok(ports)
}

/// The registration of a new instance of `platform` and the registry it goes in, with its paths under the data
/// root `root` (`instances-android/<name>` for Android)
fn registration(
    platform: Platform,
    root: &Path,
    ios_registry: &Path,
    name: &str,
    udid: &str,
    port: u16,
) -> (PathBuf, Registered) {
    let (data_dir, socket) = match platform {
        Platform::Ios => instance::paths_for(root, name),
        Platform::Android => instance::android_paths_for(root, name),
    };
    let reg = Registered {
        name: name.into(),
        managed: Managed { socket, data_dir, udid: udid.into(), port, id: uuid::Uuid::new_v4().simple().to_string() },
        settings: Vec::new(),
    };
    (registry_for(platform, ios_registry), reg)
}

/// `<name>.env` written in `dir`, its reservation there gone
fn register(dir: &Path, reg: &Registered) -> anyhow::Result<()> {
    let name = &reg.name;
    let text = instance::render(reg).context("a path this format can't hold")?;
    write_file(dir, &format!("{name}.env"), text.as_bytes())?;
    std::fs::remove_file(dir.join(format!("{name}.pending")))?;
    Ok(())
}

/// The Android devices adb reaches now, by id (`ro.serialno`, `emulator:<AVD>`); the error when adb can't be asked
async fn android_devices() -> Result<Vec<String>, String> {
    use ictl_android_daemon::devices;
    let mut cache = devices::PropsCache::new();
    match devices::discover(&Default::default(), &mut cache).await {
        Ok(found) => Ok(found.devices.iter().map(|d| d.id.to_string()).collect()),
        Err(e) => Err(e.to_string()),
    }
}

/// `udid` among the devices adb `reached` (`--force` not given); adb that can't be asked is said as such, with its
/// error
fn check_android_reach(udid: &str, reached: Result<Vec<String>, String>) -> anyhow::Result<()> {
    let reached = match reached {
        Ok(r) => r,
        Err(e) => bail!(
            "{}",
            ictl_l10n::trf!(
                "连不上 adb（{e}），查不了 {udid}；设备现在不在也要登记就加 --force",
                "adb couldn't be reached ({e}), so {udid} can't be checked; to register it while it isn't, add --force"
            )
        ),
    };
    let list = if reached.is_empty() { "-".to_owned() } else { reached.join(", ") };
    ensure!(
        reached.iter().any(|d| d == udid),
        "{}",
        ictl_l10n::trf!(
            "adb 连不到 {udid}（现在连着的：{list}）；设备现在不在也要登记就加 --force",
            "adb doesn't reach {udid} (it reaches: {list}); to register it while it isn't, add --force"
        )
    );
    Ok(())
}

/// An Android device's id is `ro.serialno`, or `emulator:<AVD>` for an emulator; an emulator's adb serial
/// (`emulator-5554`, its console port, another device's tomorrow) never is, `--force` or not
fn check_android_id(udid: &str) -> anyhow::Result<()> {
    let serial = udid.strip_prefix("emulator-").is_some_and(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
    ensure!(
        !serial,
        "{}",
        ictl_l10n::trf!(
            "{udid} 是模拟器的 adb 序列号，不是它的 id：模拟器的 id 是 emulator:<AVD 名>（iphone-control devices 会列出）",
            "{udid} is the emulator's adb serial, not its id: an emulator's id is emulator:<AVD name> (iphone-control devices lists them)"
        )
    );
    Ok(())
}

/// An iOS check of `instance add` that failed, `e`: on a host whose default instance is Android (`default`), with no
/// `--platform` given, one more line says how to add an Android phone (ruling R17)
fn android_hint(e: anyhow::Error, platform_given: bool, default: Platform) -> anyhow::Error {
    if platform_given || default != Platform::Android {
        return e;
    }
    anyhow::anyhow!(
        "{e:#}\n{}",
        ictl_l10n::tr!("Android 手机要加 --platform android。", "For an Android phone, add --platform android.")
    )
}

#[allow(clippy::too_many_arguments)]
async fn add(
    socket: &Path,
    name: &str,
    device: Option<&str>,
    port: Option<u16>,
    force: bool,
    yes: bool,
    resume: bool,
    platform: Option<PlatformArg>,
) -> anyhow::Result<()> {
    ensure!(
        instance::valid_name(name),
        "{}",
        ictl_l10n::trf!(
            "实例名 {name:?} 不对：小写字母、数字和 -，以字母或数字开头，最长 32 个字符，不能是 default",
            "The instance name {name:?} isn't valid: lower-case letters, digits and -, starting with a letter or digit, 32 at most, not default"
        )
    );
    let registry = instance::registry_dir()?;
    let platform_given = platform.is_some();
    // going on without --platform: where its reservation is
    let platform = match platform {
        Some(p) => p.into(),
        None if resume && android_registry_dir(&registry).join(format!("{name}.pending")).exists() => Platform::Android,
        None => Platform::Ios,
    };
    // where it is registered (the lock is the iOS registry's, for both)
    let own = registry_for(platform, &registry);
    let pending_before = if resume { Some(read_pending(&own, name)?) } else { None };
    let udid = match (device, &pending_before) {
        (Some(d), Some(p)) if !d.eq_ignore_ascii_case(&p.udid) => {
            bail!(
                "{}",
                ictl_l10n::trf!("{name}.pending 预约的是 {}，不是 {d}", "{name}.pending reserved {}, not {d}", p.udid)
            )
        }
        (Some(d), _) => d.trim().to_owned(),
        (None, Some(p)) => p.udid.clone(),
        (None, None) => bail!("--device"),
    };
    if platform == Platform::Android {
        check_android_id(&udid)?;
    }
    // 1. outside the locks: what the default instance does now, confirmed
    let seen = default_state(socket).await?;
    let plan = default_plan(platform, &udid, &seen)?;
    match &plan {
        DefaultPlan::Pin { current } => println!(
            "{}",
            ictl_l10n::trf!(
                "默认实例会固定控制 {current}；新实例 {name} 控制 {udid}。",
                "The default instance stays on {current} for good; the new instance {name} controls {udid}."
            )
        ),
        DefaultPlan::Leave => {
            println!("{}", ictl_l10n::trf!("新实例 {name} 控制 {udid}。", "The new instance {name} controls {udid}."))
        }
    }
    if !yes {
        ensure!(
            std::io::IsTerminal::is_terminal(&std::io::stdin()),
            "{}",
            ictl_l10n::tr!(
                "没有终端可以确认：确认无误就加 --yes",
                "No terminal to confirm on: add --yes if this is right"
            )
        );
        print!("{}", ictl_l10n::tr!("继续？[y/N] ", "Go on? [y/N] "));
        std::io::Write::flush(&mut std::io::stdout())?;
        let mut line = String::new();
        std::io::stdin().read_line(&mut line)?;
        ensure!(matches!(line.trim(), "y" | "Y" | "yes"), "{}", ictl_l10n::tr!("没有添加", "Not added"));
    }
    // 2. the locks, and the same again (left as it is: still to be left)
    let _registry_lock = lock_registry(&registry)?;
    let _maintenance = ictl_daemon::maintenance::shared()
        .context(ictl_l10n::tr!("正在升级，稍后再添加", "An update is under way; add it later"))?;
    let now = default_state(socket).await?;
    let unchanged = match &plan {
        DefaultPlan::Pin { .. } => now == seen,
        DefaultPlan::Leave => default_plan(platform, &udid, &now).ok() == Some(DefaultPlan::Leave),
    };
    ensure!(
        unchanged,
        "{}",
        ictl_l10n::tr!(
            "确认之后默认实例的设备变了，没有添加；重新运行",
            "The default instance's device changed after it was confirmed; not added. Run it again"
        )
    );
    // 3. the checks
    let root = check_root(&now.data_dir)?;
    // the default daemon must read the registry of its platform beside the one written here: one started with
    // another XDG_CONFIG_HOME would miss the instance, and choose its device as before
    let expected = registry_for(now.platform, &registry);
    ensure!(
        same_dir(&now.registry, &expected),
        "{}",
        ictl_l10n::trf!(
            "默认守护进程读的实例登记是 {}，这里写的是 {}（设置目录不同）：用同样的设置重启它再添加",
            "The default daemon reads the instance registry {}, this writes {} (another settings directory): restart it with the same settings, then add",
            now.registry.display(),
            expected.display()
        )
    );
    if platform == Platform::Ios {
        check_anisette(&root).map_err(|e| android_hint(e, platform_given, now.platform))?;
    }
    let taken: Vec<u16> =
        registry_checks(&registry, platform, name, &udid, resume)?.into_iter().chain([default_port()]).collect();
    let port = match port.or(pending_before.as_ref().map(|p| p.port)) {
        Some(p) => {
            ensure!(
                !taken.contains(&p),
                "{}",
                ictl_l10n::trf!("端口 {p} 已经有实例在用", "The port {p} is another instance's")
            );
            ensure!(port_free(p), "{}", ictl_l10n::trf!("端口 {p} 被占着", "The port {p} is in use"));
            p
        }
        None => (FIRST_PORT..FIRST_PORT + 100)
            .find(|p| !taken.contains(p) && port_free(*p))
            .context(ictl_l10n::tr!("找不到空的端口：用 --port 指定", "No free port found: give one with --port"))?,
    };
    if !force {
        match platform {
            Platform::Ios => {
                let connected = ictl_device::list_devices().await.unwrap_or_default();
                if !connected.iter().any(|d| d.udid.eq_ignore_ascii_case(&udid)) {
                    let e = anyhow::anyhow!(
                        "{}",
                        ictl_l10n::trf!(
                            "{udid} 没接在 USB 上（iphone-control devices 列出接着的）；设备现在不在也要登记就加 --force",
                            "{udid} isn't on USB (iphone-control devices lists what is); to register it while it isn't, add --force"
                        )
                    );
                    return Err(android_hint(e, platform_given, now.platform));
                }
            }
            Platform::Android => check_android_reach(&udid, android_devices().await)?,
        }
    }
    // 4. the reservation (from here on the default instance keeps clear of the device), and the anchor the first time
    if platform == Platform::Android {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&own)?;
    }
    let pending = Pending { name: name.into(), udid: udid.clone(), port, started: unix_now() };
    write_file(&own, &format!("{name}.pending"), &serde_json::to_vec_pretty(&pending)?)?;
    if instance::anchor()?.is_none() {
        instance::write_anchor(&instance::Anchor { registry: registry.clone(), root: root.clone() })?;
    }
    // 5. the default instance pinned to what it has, if nothing changed since it was confirmed
    let pinned = match plan {
        DefaultPlan::Pin { current } => {
            let token =
                match ask(socket, Request::PinCurrent { udid: current.clone(), expect_token: now.token.clone() })
                    .await?
                {
                    Response::Text { text, .. } => text,
                    Response::Error { message, .. } => {
                        let _ = std::fs::remove_file(own.join(format!("{name}.pending")));
                        bail!("{message}");
                    }
                    Response::Image { .. } => bail!("unexpected"),
                };
            let after = default_state(socket).await?;
            if after.token != token {
                let _ = std::fs::remove_file(own.join(format!("{name}.pending")));
                bail!(
                    "{}",
                    ictl_l10n::tr!(
                        "默认实例的选择又变了，没有添加",
                        "The default instance's selection changed again; not added"
                    )
                );
            }
            Some(current)
        }
        DefaultPlan::Leave => None,
    };
    // 6. the registration
    let (own, reg) = registration(platform, &root, &registry, name, &udid, port);
    register(&own, &reg)?;
    match &pinned {
        Some(current) => println!(
            "{}",
            ictl_l10n::trf!(
                "已登记 {name}，默认实例已固定在 {current}",
                "Registered {name}; the default instance is pinned to {current}"
            )
        ),
        None => println!("{}", ictl_l10n::trf!("已登记 {name}", "Registered {name}")),
    }
    // 7. the services, started and checked; 8. stopped and the registration removed again when they don't come up
    let started = match crate::service::instance_install(name) {
        Ok(_) => wait_started(&reg, force).await,
        Err(e) => Err(e),
    };
    if let Err(e) = started {
        eprintln!("{e:#}");
        if crate::service::instance_stop(name) {
            let _ = crate::service::instance_remove_files(name, others_left(&registry));
            let _ = std::fs::remove_file(own.join(format!("{name}.env")));
            match &pinned {
                Some(current) => bail!(
                    "{}",
                    ictl_l10n::trf!(
                        "{name} 没起来，已撤回登记；默认实例仍固定在 {current}",
                        "{name} didn't come up and its registration was taken back; the default instance stays pinned to {current}"
                    )
                ),
                None => bail!(
                    "{}",
                    ictl_l10n::trf!(
                        "{name} 没起来，已撤回登记",
                        "{name} didn't come up and its registration was taken back"
                    )
                ),
            }
        }
        bail!(
            "{}",
            ictl_l10n::trf!(
                "{name} 没起来，服务也没能停下，登记留着：查看后用 instance remove {name}",
                "{name} didn't come up and its services couldn't be stopped, so the registration stays: look into it, then instance remove {name}"
            )
        );
    }
    println!(
        "{}",
        ictl_l10n::trf!(
            "实例 {name} 已启动：控制台 http://127.0.0.1:{port}/（令牌和默认实例一样），MCP：iphone-control --instance {name} mcp-config",
            "The instance {name} is running: control page http://127.0.0.1:{port}/ (the same tokens as the default one), MCP: iphone-control --instance {name} mcp-config"
        )
    );
    Ok(())
}

fn read_pending(registry: &Path, name: &str) -> anyhow::Result<Pending> {
    let p = registry.join(format!("{name}.pending"));
    let b = std::fs::read(&p).with_context(|| {
        ictl_l10n::trf!("{} 不在：没有要继续的添加", "{} isn't there: nothing to continue", p.display())
    })?;
    Ok(serde_json::from_slice(&b)?)
}

fn write_file(dir: &Path, name: &str, data: &[u8]) -> anyhow::Result<()> {
    instance::write_file(dir, name, data).with_context(|| dir.join(name).display().to_string())
}

fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// The new instance is up: its daemon answers as that instance, of this version, with its device (held, or with
/// `force` maybe not connected yet), and its control page answers on its port, reaching that daemon
async fn wait_started(reg: &Registered, force: bool) -> anyhow::Result<()> {
    let deadline = tokio::time::Instant::now() + START_WAIT;
    let m = &reg.managed;
    let mut why = String::new();
    while tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let s = match tokio::time::timeout(Duration::from_secs(2), snapshot(&m.socket)).await {
            Ok(Ok(s)) => s,
            Ok(Err(e)) => {
                why = e.to_string();
                continue;
            }
            Err(_) => continue,
        };
        let ok_id = s.instance.as_ref().is_some_and(|i| i.name == reg.name && i.id == m.id);
        let ok_version = s.version.as_deref() == Some(env!("CARGO_PKG_VERSION"));
        let held = s.device.as_ref().is_some_and(|d| d.udid.eq_ignore_ascii_case(&m.udid));
        let waiting = force && s.state == ictl_daemon::machine::DeviceState::Absent;
        if !(ok_id && ok_version && (held || waiting)) {
            why = ictl_l10n::trf!("守护进程状态：{}", "the daemon's state: {}", s.state_describe());
            continue;
        }
        // whose viewer answers on the port, asked without a token: what listens there isn't known yet
        match crate::update::viewer_identity(m.port).await {
            Some((name, id)) if name == reg.name && id == m.id => return Ok(()),
            Some((name, _)) => {
                why = ictl_l10n::trf!("端口 {} 上的控制台是 {name} 的", "the control page on {} is {name}'s", m.port)
            }
            None => why = ictl_l10n::trf!("端口 {} 上没有控制台应答", "no control page answers on {}", m.port),
        }
    }
    bail!("{}", ictl_l10n::trf!("{} 秒内没起来：{why}", "not up within {} s: {why}", START_WAIT.as_secs()))
}

/// The device a daemon has, for people: in the words of its platform (`Pixel 8a (Pixel 8a Android 16, …)`, `iPad
/// (iPad13,1 iOS 18.0, …)`)
fn device_text(s: &DaemonSnapshot) -> Option<String> {
    s.device.as_ref().map(|d| match s.platform() {
        Platform::Ios => ictl_daemon::core::device_label(d),
        Platform::Android => ictl_android_daemon::devices::device_label(d),
    })
}

/// `instance list`: the instances of both platforms, by name
async fn list(default_socket: &Path) -> anyhow::Result<()> {
    let registry = instance::registry_dir()?;
    let (registered, pending) = scan_both(&registry)?;
    let mut rows = vec![(instance::DEFAULT.to_owned(), default_socket.to_owned(), None, default_port())];
    rows.extend(
        registered
            .iter()
            .map(|(_, r)| (r.name.clone(), r.managed.socket.clone(), Some(r.managed.udid.clone()), r.managed.port)),
    );
    for (name, socket, udid, port) in rows {
        let line = match tokio::time::timeout(Duration::from_secs(2), snapshot(&socket)).await {
            Ok(Ok(s)) => {
                let device = device_text(&s).or(udid).unwrap_or_else(|| "-".into());
                format!("{name:<10} {device:<40} {:<24} :{port}", s.state_describe())
            }
            _ => format!(
                "{name:<10} {:<40} {:<24} :{port}",
                udid.unwrap_or_else(|| "-".into()),
                ictl_l10n::tr!("连不上（没在运行）", "not answering (not running)")
            ),
        };
        println!("{line}");
    }
    for (_, p) in &pending {
        println!(
            "{}",
            ictl_l10n::trf!(
                "{:<10} {:<40} 添加没做完：instance add --resume {} 继续，或 instance remove {} 清掉",
                "{:<10} {:<40} add not finished: instance add --resume {} to continue, or instance remove {} to clear it",
                p.name,
                p.udid,
                p.name,
                p.name
            )
        );
    }
    Ok(())
}

/// `instance remove <n>`: stopped first, and only once confirmed stopped are its services and registration removed
/// (with `purge`, its data directory too). What it left on its devices goes as it does at `service stop`
async fn remove(name: &str, purge: bool) -> anyhow::Result<()> {
    ensure!(
        instance::valid_name(name),
        "{}",
        ictl_l10n::trf!("实例名 {name:?} 不对", "The instance name {name:?} isn't valid")
    );
    let registry = instance::registry_dir()?;
    let _registry_lock = lock_registry(&registry)?;
    let _maintenance = ictl_daemon::maintenance::shared()
        .context(ictl_l10n::tr!("正在升级，稍后再移除", "An update is under way; remove it later"))?;
    // the iOS registration read first, an error in the words of before; then on either side
    instance::read(&registry, name)?;
    let found = instance::find(&registry, name)?;
    let Some((platform, reg)) = found else {
        let pending: Vec<PathBuf> = [Platform::Ios, Platform::Android]
            .iter()
            .map(|p| registry_for(*p, &registry).join(format!("{name}.pending")))
            .filter(|p| p.exists())
            .collect();
        ensure!(!pending.is_empty(), "{}", ictl_l10n::trf!("没有实例 {name}", "There is no instance {name}"));
        for p in &pending {
            std::fs::remove_file(p)?;
        }
        println!("{}", ictl_l10n::trf!("已清掉 {name} 没做完的添加", "Cleared {name}'s unfinished add"));
        return Ok(());
    };
    let own = registry_for(platform, &registry);
    let pending = own.join(format!("{name}.pending"));
    if !crate::service::instance_stop(name) {
        bail!(
            "{}",
            ictl_l10n::trf!(
                "{name} 的服务没能停下，登记留着",
                "{name}'s services couldn't be stopped, so its registration stays"
            )
        );
    }
    // stopped for sure: its daemon's lifecycle lock held here (a daemon started by hand, or stuck answering
    // nothing, still holds it), and kept until the registration and its directory are gone
    let root_dir = ictl_daemon::Config::from_env(&ictl_daemon::protocol::default_data_dir()).root;
    let _stopped = held_lifecycle(&root_dir, name, &reg.managed.socket).await?.with_context(|| {
        ictl_l10n::trf!(
            "{name} 的守护进程还在运行（不是服务启动的，或者卡住了），登记留着",
            "{name}'s daemon still runs (not started by its service, or stuck), so its registration stays"
        )
    })?;
    // what --purge deletes: the instance's own directory as worked out from the data root and its name, never a
    // path the registration names elsewhere
    let purge_dir = if purge { Some(purge_target(&root_dir, platform, name, &reg.managed.data_dir)?) } else { None };
    // its background WDAs, as `service stop` ends them: by its id, on the devices whose lease can be taken (an
    // Android instance has none)
    if platform == Platform::Ios {
        let mut cfg = ictl_daemon::Config::from_env(&reg.managed.data_dir);
        (cfg.instance, cfg.instance_id, cfg.root) = (Some(name.into()), reg.managed.id.clone(), root_dir.clone());
        for (udid, s) in ictl_daemon::detached::end_recorded(&cfg).await {
            println!("  WDA {udid}: {s:?}");
        }
    }
    crate::service::instance_remove_files(name, others_left(&registry))?;
    std::fs::remove_file(own.join(format!("{name}.env")))?;
    let _ = std::fs::remove_file(&pending);
    if let Some(dir) = purge_dir {
        std::fs::remove_dir_all(&dir)
            .or_else(|e| if e.kind() == std::io::ErrorKind::NotFound { Ok(()) } else { Err(e) })?;
    }
    println!("{}", ictl_l10n::trf!("已移除实例 {name}", "Removed the instance {name}"));
    Ok(())
}

/// The instance's lifecycle locks, tried for a few seconds (a stopped service's process may take a moment to end):
/// its own in the data root (kept while it is removed: a daemon starting meanwhile waits for it, then finds no
/// registration), and the one beside its socket (a daemon of before without the first). `None`: a daemon still holds
/// one
async fn held_lifecycle(root: &Path, name: &str, socket: &Path) -> anyhow::Result<Option<(FileLock, FileLock)>> {
    for _ in 0..50 {
        if let Some(own) = instance::try_lock(root, name)?
            && let Some(beside) = ictl_daemon::try_lifecycle_lock(socket)?
        {
            return Ok(Some((own, beside)));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Ok(None)
}

/// The directory `instance remove --purge` may delete: `<root>/instances/<name>` (`<root>/instances-android/<name>`
/// for an Android instance), and only when the registration names that one, with no link on the way (a registration
/// pointing elsewhere, at the data root say, deletes nothing)
fn purge_target(root: &Path, platform: Platform, name: &str, registered: &Path) -> anyhow::Result<PathBuf> {
    ensure!(instance::valid_name(name), "invalid instance name");
    let parent = root.join(match platform {
        Platform::Ios => "instances",
        Platform::Android => ANDROID_REGISTRY,
    });
    let want = parent.join(name);
    let refuse = || {
        anyhow::anyhow!(
            "{}",
            ictl_l10n::trf!(
                "登记的数据目录 {} 不是 {}：不删（--purge 只删实例自己的目录）",
                "The registered data directory {} isn't {}: not deleted (--purge deletes the instance's own directory only)",
                registered.display(),
                want.display()
            )
        )
    };
    ensure!(registered == want, refuse());
    for p in [root, parent.as_path(), want.as_path()] {
        match std::fs::symlink_metadata(p) {
            Ok(m) if m.file_type().is_symlink() || !m.is_dir() => return Err(refuse()),
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && p == want => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(want)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// --purge deletes `<root>/instances/<name>` only: not a registration naming another directory (the data root, a
    /// sibling, a path with `..`), nor one reached through a link
    #[cfg(unix)]
    #[test]
    fn purge_deletes_the_instance_s_own_directory_only() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("data");
        std::fs::create_dir_all(root.join("instances/ipad")).unwrap();
        let own = root.join("instances/ipad");
        assert_eq!(purge_target(&root, Platform::Ios, "ipad", &own).unwrap(), own);
        for bad in
            [root.clone(), root.join("instances"), root.join("instances/phone"), root.join("instances/ipad/../phone")]
        {
            assert!(purge_target(&root, Platform::Ios, "ipad", &bad).is_err(), "{}", bad.display());
        }
        std::fs::create_dir_all(tmp.path().join("elsewhere")).unwrap();
        std::fs::remove_dir(&own).unwrap();
        std::os::unix::fs::symlink(tmp.path().join("elsewhere"), &own).unwrap();
        assert!(purge_target(&root, Platform::Ios, "ipad", &own).is_err(), "a link");
        std::fs::remove_file(&own).unwrap();
        assert_eq!(
            purge_target(&root, Platform::Ios, "ipad", &own).unwrap(),
            own,
            "gone already: nothing to delete, no error"
        );
    }

    /// A daemon's lifecycle lock held: remove can't take it (so the instance isn't removed under it); let go: it can
    #[tokio::test]
    async fn a_running_daemon_keeps_its_lifecycle_lock() {
        let tmp = tempfile::tempdir().unwrap();
        let socket = tmp.path().join("ctl.sock");
        let held = ictl_fs::FileLock::lock_exclusive(&socket.with_extension("lock")).unwrap();
        assert!(ictl_daemon::try_lifecycle_lock(&socket).unwrap().is_none());
        drop(held);
        let free = ictl_daemon::try_lifecycle_lock(&socket).unwrap();
        assert!(free.is_some(), "lifecycle lock should be free immediately after drop");
        drop(free);
        assert!(held_lifecycle(tmp.path(), "tablet", &socket).await.unwrap().is_some());
        let never = tmp.path().join("other/ctl.sock");
        assert!(ictl_daemon::try_lifecycle_lock(&never).unwrap().is_some(), "never started: free");
    }

    fn en<T>(f: impl FnOnce() -> T) -> T {
        ictl_l10n::with_lang(ictl_l10n::Lang::En, f)
    }

    /// An empty iOS registry `<tmp>/instances` and the Android one beside it; returns the iOS one
    fn registries() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let ios = tmp.path().join("instances");
        let android = android_registry_dir(&ios);
        std::fs::create_dir_all(&ios).unwrap();
        std::fs::create_dir_all(&android).unwrap();
        (tmp, ios, android)
    }

    fn registered(dir: &Path, name: &str, udid: &str, port: u16) {
        let reg = Registered {
            name: name.into(),
            managed: Managed {
                socket: dir.join(name).join("ctl.sock"),
                data_dir: dir.join(name),
                udid: udid.into(),
                port,
                id: format!("id-{name}"),
            },
            settings: Vec::new(),
        };
        std::fs::write(dir.join(format!("{name}.env")), instance::render(&reg).unwrap()).unwrap();
    }

    fn pending(dir: &Path, name: &str, udid: &str, port: u16) {
        let p = Pending { name: name.into(), udid: udid.into(), port, started: 0 };
        std::fs::write(dir.join(format!("{name}.pending")), serde_json::to_vec(&p).unwrap()).unwrap();
    }

    /// Names, devices and ports are unique across both registries: a name registered or reserved on the other
    /// platform is refused with the words of a name taken on the same one, a device given to an instance on either
    /// is refused, and the ports of both are taken
    #[test]
    fn a_name_taken_on_either_platform_is_refused() {
        let (_tmp, ios, android) = registries();
        registered(&ios, "ipad", "00008110-AAAA", 8201);
        pending(&ios, "phone", "00008110-BBBB", 8202);
        registered(&android, "pixel", "0A1B2C3D4E5F", 8203);
        pending(&android, "emu", "emulator:ictl-ci", 8204);
        let check = |p, name: &str, udid: &str, resume| en(|| registry_checks(&ios, p, name, udid, resume));
        for p in [Platform::Ios, Platform::Android] {
            for name in ["ipad", "pixel"] {
                let e = check(p, name, "NEW", false).unwrap_err().to_string();
                assert_eq!(e, format!("There is an instance {name} already"), "{p} {name}");
            }
        }
        // reserved on the other side: taken, even with --resume (that one goes on on its own side)
        for (p, name) in [(Platform::Android, "phone"), (Platform::Ios, "emu")] {
            let e = check(p, name, "NEW", true).unwrap_err().to_string();
            assert_eq!(e, format!("There is an instance {name} already"), "{p} {name}");
        }
        // reserved on its own side: the words of before, and --resume goes on with it
        let e = check(Platform::Android, "emu", "emulator:ictl-ci", false).unwrap_err().to_string();
        assert!(e.starts_with("emu has an add that didn't finish"), "{e}");
        let ports = check(Platform::Android, "emu", "emulator:ictl-ci", true).unwrap();
        assert_eq!(ports, [8201, 8202, 8203], "every port but its own reservation's");
        // a device given on either side
        for (p, udid, by) in [(Platform::Android, "00008110-aaaa", "ipad"), (Platform::Ios, "0A1B2C3D4E5F", "pixel")] {
            let e = check(p, "new", udid, false).unwrap_err().to_string();
            assert_eq!(e, format!("{udid} belongs to the instance {by} already"));
        }
        let ports = check(Platform::Ios, "new", "00008110-CCCC", false).unwrap();
        assert_eq!(ports, [8201, 8202, 8203, 8204]);
    }

    /// An Android instance is registered in `instances-android`, with its directory and socket there; its
    /// reservation goes, and the iOS registry is left alone. An iOS one as before
    #[test]
    fn an_android_instance_is_written_to_its_own_registry_with_android_paths() {
        let (tmp, ios, android) = registries();
        let root = tmp.path().join("data");
        let (dir, reg) = registration(Platform::Android, &root, &ios, "pixel", "emulator:ictl-ci", 8205);
        assert_eq!(dir, android);
        assert_eq!(reg.managed.data_dir, root.join("instances-android/pixel"));
        assert_eq!(
            (reg.managed.data_dir.clone(), reg.managed.socket.clone()),
            instance::android_paths_for(&root, "pixel")
        );
        assert_eq!((reg.managed.udid.as_str(), reg.managed.port), ("emulator:ictl-ci", 8205));
        pending(&android, "pixel", "emulator:ictl-ci", 8205);
        register(&dir, &reg).unwrap();
        assert!(android.join("pixel.env").exists() && !android.join("pixel.pending").exists());
        assert!(!ios.join("pixel.env").exists());
        assert_eq!(instance::find(&ios, "pixel").unwrap(), Some((Platform::Android, reg)));
        let (dir, reg) = registration(Platform::Ios, &root, &ios, "ipad", "00008110-AAAA", 8206);
        assert_eq!(dir, ios);
        assert_eq!((reg.managed.data_dir, reg.managed.socket), instance::paths_for(&root, "ipad"));
    }

    fn default_on(platform: Platform, current: Option<&str>) -> DefaultState {
        DefaultState {
            platform,
            current: current.map(Into::into),
            token: "b:0".into(),
            data_dir: "/d".into(),
            registry: "/c/instances".into(),
        }
    }

    /// A default instance of the other platform is neither pinned nor asked about its device, either way round;
    /// one of the same platform as before for iOS
    #[test]
    fn adding_across_platforms_skips_the_default_daemon_pin() {
        let plan = |new, default: &DefaultState, udid: &str| en(|| default_plan(new, udid, default));
        for current in [None, Some("emulator:ictl-ci"), Some("00008110-AAAA")] {
            let android = default_on(Platform::Android, current);
            assert_eq!(plan(Platform::Ios, &android, "00008110-AAAA").unwrap(), DefaultPlan::Leave, "{current:?}");
            let ios = default_on(Platform::Ios, current);
            assert_eq!(plan(Platform::Android, &ios, "emulator:ictl-ci").unwrap(), DefaultPlan::Leave, "{current:?}");
        }
        let ios = default_on(Platform::Ios, Some("00008110-AAAA"));
        assert_eq!(
            plan(Platform::Ios, &ios, "00008110-BBBB").unwrap(),
            DefaultPlan::Pin { current: "00008110-AAAA".into() }
        );
        assert_eq!(
            plan(Platform::Ios, &ios, "00008110-aaaa").unwrap_err().to_string(),
            "The default instance controls 00008110-aaaa: have it control another device first (iphone-control select), then give this one to the new instance"
        );
        assert!(
            plan(Platform::Ios, &default_on(Platform::Ios, None), "00008110-BBBB")
                .unwrap_err()
                .to_string()
                .starts_with("The default instance controls no device and has none selected"),
        );
    }

    /// The default Android instance isn't pinned: only the device it controls can't be given to the new one, in the
    /// words iOS uses
    #[test]
    fn an_android_instance_refuses_the_default_android_daemon_s_current_device() {
        let plan = |default: &DefaultState, udid: &str| en(|| default_plan(Platform::Android, udid, default));
        let android = default_on(Platform::Android, Some("emulator:ictl-ci"));
        assert_eq!(
            plan(&android, "emulator:ictl-ci").unwrap_err().to_string(),
            "The default instance controls emulator:ictl-ci: have it control another device first (iphone-control select), then give this one to the new instance"
        );
        assert_eq!(plan(&android, "0A1B2C3D4E5F").unwrap(), DefaultPlan::Leave);
        assert_eq!(plan(&default_on(Platform::Android, None), "0A1B2C3D4E5F").unwrap(), DefaultPlan::Leave);
    }

    /// F2: an adb serial is never an Android device's id, `--force` or not: `emulator-5554` is refused, saying what an
    /// emulator's id is; ids are taken as before
    #[test]
    fn an_emulator_s_adb_serial_is_refused_as_an_id() {
        for serial in ["emulator-5554", "emulator-5556", "emulator-1"] {
            let e = ictl_l10n::with_lang(ictl_l10n::Lang::En, || check_android_id(serial)).unwrap_err().to_string();
            assert_eq!(
                e,
                format!(
                    "{serial} is the emulator's adb serial, not its id: an emulator's id is emulator:<AVD name> (iphone-control devices lists them)"
                )
            );
            let zh = ictl_l10n::with_lang(ictl_l10n::Lang::Zh, || check_android_id(serial)).unwrap_err().to_string();
            assert!(zh.contains("emulator:<AVD 名>"), "{zh}");
        }
        for id in ["emulator:ictl-ci", "0A1B2C3D4E5F", "emulator-", "emulator-55x4", "xemulator-5554"] {
            assert!(check_android_id(id).is_ok(), "{id}");
        }
    }

    /// m9: adb that can't be asked is said as such, with its error, not as a device it doesn't reach among none
    #[test]
    fn adb_that_cannot_be_asked_is_said_so() {
        let en = |r| ictl_l10n::with_lang(ictl_l10n::Lang::En, || check_android_reach("0A1B2C3D4E5F", r));
        let e = en(Err("Connection refused (os error 61)".into())).unwrap_err().to_string();
        assert_eq!(
            e,
            "adb couldn't be reached (Connection refused (os error 61)), so 0A1B2C3D4E5F can't be checked; to register it while it isn't, add --force"
        );
        let e = en(Ok(vec!["emulator:ictl-ci".into()])).unwrap_err().to_string();
        assert_eq!(
            e,
            "adb doesn't reach 0A1B2C3D4E5F (it reaches: emulator:ictl-ci); to register it while it isn't, add --force"
        );
        assert!(en(Ok(vec!["emulator:ictl-ci".into(), "0A1B2C3D4E5F".into()])).is_ok());
    }

    /// R17: `instance add` without `--platform` is iOS; when its iOS checks fail on a host whose default instance is
    /// Android, one line says how to add an Android phone. Not with `--platform` given, nor beside an iOS default
    #[test]
    fn a_failed_ios_check_beside_an_android_default_points_to_platform_android() {
        let en = |given, default| {
            ictl_l10n::with_lang(ictl_l10n::Lang::En, || {
                android_hint(anyhow::anyhow!("0A1B2C3D4E5F isn't on USB"), given, default).to_string()
            })
        };
        assert_eq!(
            en(false, Platform::Android),
            "0A1B2C3D4E5F isn't on USB\nFor an Android phone, add --platform android."
        );
        assert_eq!(en(true, Platform::Android), "0A1B2C3D4E5F isn't on USB");
        assert_eq!(en(false, Platform::Ios), "0A1B2C3D4E5F isn't on USB");
        let zh = ictl_l10n::with_lang(ictl_l10n::Lang::Zh, || {
            android_hint(anyhow::anyhow!("x"), false, Platform::Android).to_string()
        });
        assert_eq!(zh, "x\nAndroid 手机要加 --platform android。");
    }

    /// The registry the default daemon must report reading is its own platform's: the Android one beside the iOS
    /// registry for an Android daemon, the iOS one as before
    #[test]
    fn the_default_daemon_reads_its_own_platform_s_registry() {
        let ios = Path::new("/c/instances");
        assert_eq!(registry_for(Platform::Ios, ios), ios);
        assert_eq!(registry_for(Platform::Android, ios), Path::new("/c/instances-android"));
    }

    /// `instance check` finds a registration on either side, so an Android instance's services aren't skipped
    #[test]
    fn instance_check_finds_an_android_registration() {
        let (_tmp, ios, android) = registries();
        registered(&android, "pixel", "0A1B2C3D4E5F", 8201);
        registered(&ios, "ipad", "00008110-AAAA", 8202);
        pending(&android, "emu", "emulator:ictl-ci", 8203);
        assert_eq!(check_registered(&ios, "pixel"), Ok(()));
        assert_eq!(check_registered(&ios, "ipad"), Ok(()));
        for name in ["emu", "other"] {
            assert_eq!(
                en(|| check_registered(&ios, name)),
                Err(format!("The instance {name} isn't registered (or is still being added)"))
            );
        }
        std::fs::write(android.join("bad.env"), "IPHONE_UDID=x\n").unwrap();
        let e = check_registered(&ios, "bad").unwrap_err();
        assert!(e.starts_with(&android.join("bad.env").display().to_string()), "{e}");
    }

    /// --purge of an Android instance deletes `<root>/instances-android/<name>` only: not the iOS directory of the
    /// same name, nor anything else
    #[test]
    fn purging_an_android_instance_removes_only_its_own_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("data");
        let own = root.join("instances-android/pixel");
        std::fs::create_dir_all(&own).unwrap();
        std::fs::create_dir_all(root.join("instances/pixel")).unwrap();
        assert_eq!(purge_target(&root, Platform::Android, "pixel", &own).unwrap(), own);
        for bad in [
            root.clone(),
            root.join("instances-android"),
            root.join("instances/pixel"),
            root.join("instances-android/other"),
            root.join("instances-android/pixel/../other"),
        ] {
            assert!(purge_target(&root, Platform::Android, "pixel", &bad).is_err(), "{}", bad.display());
        }
        assert!(purge_target(&root, Platform::Ios, "pixel", &own).is_err(), "an iOS instance: its own side only");
        std::fs::create_dir_all(tmp.path().join("elsewhere")).unwrap();
        std::fs::remove_dir(&own).unwrap();
        std::os::unix::fs::symlink(tmp.path().join("elsewhere"), &own).unwrap();
        assert!(purge_target(&root, Platform::Android, "pixel", &own).is_err(), "a link");
    }

    fn snapshot_of(registry: &str, device: Option<ictl_daemon::protocol::DeviceInfo>) -> DaemonSnapshot {
        DaemonSnapshot {
            device,
            instance: Some(ictl_daemon::protocol::InstanceIdentity {
                name: "pixel".into(),
                id: "id".into(),
                data_dir: "/d".into(),
                root: "/d".into(),
                registry: registry.into(),
                socket: "/d/ctl.sock".into(),
                boot_id: "b".into(),
                selection_generation: 0,
            }),
            ..Default::default()
        }
    }

    /// `instance list` labels a device with the words of its daemon's platform: Android for an Android daemon, iOS
    /// as before; the instances of both registries are listed, by name
    #[test]
    fn the_list_labels_android_devices_as_android() {
        let info = |udid: &str, name: &str, model: &str, version: &str| ictl_daemon::protocol::DeviceInfo {
            udid: udid.into(),
            name: name.into(),
            product_type: model.into(),
            product_version: version.into(),
        };
        let android = snapshot_of("/c/instances-android", Some(info("0A1B2C3D4E5F", "Pixel 8a", "Pixel 8a", "16")));
        assert_eq!(en(|| device_text(&android)).as_deref(), Some("Pixel 8a (Pixel 8a Android 16, 0A1B2C3D4E5F)"));
        let ios = snapshot_of("/c/instances", Some(info("00008110-AAAA", "iPad", "iPad13,1", "18.0")));
        assert_eq!(en(|| device_text(&ios)).as_deref(), Some("iPad (iPad13,1 iOS 18.0, 00008110-AAAA)"));
        assert_eq!(device_text(&snapshot_of("/c/instances-android", None)), None);
        let (_tmp, ios, android) = registries();
        registered(&android, "pixel", "0A1B2C3D4E5F", 8201);
        registered(&ios, "ipad", "00008110-AAAA", 8202);
        registered(&ios, "zz", "00008110-BBBB", 8203);
        pending(&android, "emu", "emulator:ictl-ci", 8204);
        let (regs, pend) = scan_both(&ios).unwrap();
        let names: Vec<(Platform, &str)> = regs.iter().map(|(p, r)| (*p, r.name.as_str())).collect();
        assert_eq!(names, [(Platform::Ios, "ipad"), (Platform::Android, "pixel"), (Platform::Ios, "zz")]);
        assert_eq!(pend.iter().map(|(p, x)| (*p, x.name.as_str())).collect::<Vec<_>>(), [(Platform::Android, "emu")]);
    }

    /// The services' shared units stay while an instance of either platform is left
    #[test]
    fn instances_of_both_platforms_count_as_others_left() {
        let (_tmp, ios, android) = registries();
        registered(&ios, "ipad", "00008110-AAAA", 8201);
        assert!(!others_left(&ios));
        registered(&android, "pixel", "0A1B2C3D4E5F", 8202);
        assert!(others_left(&ios));
    }
}
