//! Interactive Apple ID sign-in, device passcode management, and TTY input helpers.

use std::io::Write;
use std::path::Path;

use anyhow::bail;

use crate::PasscodeAction;
use crate::client::{account_dir, target_device};

pub(crate) fn read_line(prompt: &str) -> anyhow::Result<String> {
    print!("{prompt}");
    std::io::stdout().flush()?;
    // Do not use Stdin's global BufReader here: it can read ahead into the
    // next menu's pasted answer, which the raw terminal reader cannot see.
    use std::io::Read;
    #[cfg(unix)]
    let own = std::os::fd::AsFd::as_fd(&std::io::stdin()).try_clone_to_owned()?;
    #[cfg(windows)]
    let own = std::os::windows::io::AsHandle::as_handle(&std::io::stdin()).try_clone_to_owned()?;
    let mut input = std::fs::File::from(own);
    let mut bytes = Vec::new();
    let mut byte = [0];
    let mut overflow = false;
    loop {
        match input.read(&mut byte) {
            Ok(0) => break,
            Ok(_) if byte[0] == b'\n' => break,
            Ok(_) => {
                if bytes.len() < 4096 {
                    bytes.push(byte[0]);
                } else {
                    overflow = true;
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error.into()),
        }
    }
    anyhow::ensure!(!overflow, "{}", ictl_l10n::tr!("输入超过 4096 字节", "Input exceeds 4096 bytes"));
    if byte[0] != b'\n' {
        bail!(
            "{}",
            ictl_l10n::tr!(
                "读不到输入（标准输入已关闭）：在终端里运行",
                "Can't read input (stdin is closed): run it in a terminal"
            )
        );
    }
    Ok(String::from_utf8(bytes)?.trim().to_owned())
}

/// RAII guard restoring terminal echo even if reading fails or panics.
struct EchoGuard<F: FnMut()>(Option<F>);

impl<F: FnMut()> Drop for EchoGuard<F> {
    fn drop(&mut self) {
        if let Some(mut restore) = self.0.take() {
            restore();
        }
    }
}

fn read_secret_with<S, R>(mut set_echo: S, read: R) -> anyhow::Result<String>
where
    S: FnMut(&str) -> bool,
    R: FnOnce() -> anyhow::Result<String>,
{
    let echo_off = set_echo("-echo");
    let _guard = echo_off.then(|| {
        EchoGuard(Some(move || {
            let _ = set_echo("echo");
        }))
    });
    read()
}

#[cfg(unix)]
fn stty(arg: &str) -> bool {
    std::process::Command::new("stty")
        .arg(arg)
        .stdin(std::fs::File::open("/dev/tty").map(std::process::Stdio::from).unwrap_or(std::process::Stdio::null()))
        .status()
        .is_ok_and(|s| s.success())
}

/// `stty echo` and `stty -echo` for the Windows console
#[cfg(windows)]
fn stty(arg: &str) -> bool {
    use windows_sys::Win32::System::Console::{
        ENABLE_ECHO_INPUT, GetConsoleMode, GetStdHandle, STD_INPUT_HANDLE, SetConsoleMode,
    };
    let mut mode = 0;
    // SAFETY: `mode` outlives the calls; on a handle that is no console they only fail
    unsafe {
        let stdin = GetStdHandle(STD_INPUT_HANDLE);
        GetConsoleMode(stdin, &mut mode) != 0
            && SetConsoleMode(stdin, if arg == "echo" { mode | ENABLE_ECHO_INPUT } else { mode & !ENABLE_ECHO_INPUT })
                != 0
    }
}

/// 不回显地读一行（用 stty 关回显，不引入额外依赖；RAII 守卫确保异常/panic 时也能恢复终端回显）
pub(crate) fn read_secret(prompt: &str) -> anyhow::Result<String> {
    read_secret_with(
        |arg| {
            let ok = stty(arg);
            if arg == "echo" {
                println!();
            }
            ok
        },
        || read_line(prompt),
    )
}

/// `login --reprovision-anisette`
pub(crate) async fn reprovision_anisette(data_dir: &Path) -> anyhow::Result<()> {
    let acct = account_dir(data_dir);
    acct.reprovision_anisette().await?;
    println!(
        "{}",
        ictl_l10n::trf!(
            "已用 {} 重新生成 anisette 状态；Apple ID 会话不受影响",
            "Made a new anisette state with {}; the Apple ID session is unaffected",
            acct.anisette_address()
        )
    );
    Ok(())
}

/// `login --confirm-anisette-origin`
pub(crate) async fn confirm_anisette_origin(data_dir: &Path) -> anyhow::Result<()> {
    let acct = account_dir(data_dir);
    if acct.confirm_anisette_origin().await? {
        println!(
            "{}",
            ictl_l10n::trf!(
                "已记下：anisette 状态是用 {} 生成的",
                "Recorded: the anisette state was made with {}",
                acct.anisette_address()
            )
        );
    } else {
        println!(
            "{}",
            ictl_l10n::tr!(
                "还没有 anisette 状态，不用确认：下次登录或签名时会用现在配置的地址生成",
                "There is no anisette state yet, nothing to confirm: the next sign-in or signing makes one with the address configured now"
            )
        );
    }
    Ok(())
}

pub(crate) async fn login(data_dir: &Path, email: Option<String>) -> anyhow::Result<()> {
    println!(
        "{}",
        ictl_l10n::tr!(
            "建议用一个专门的免费 Apple ID，不要用主账号。",
            "Use a dedicated free Apple ID, not your main account."
        )
    );
    println!(
        "{}",
        ictl_l10n::tr!(
            "密码和验证码由本程序直接发给苹果；登录时会请求 anisette 服务生成设备标识（默认第三方，可用 ICTL_ANISETTE_URL 改成自建）。",
            "The password and verification code go straight from this program to Apple; signing in asks an anisette service for device identifiers (a third-party one by default, set ICTL_ANISETTE_URL to use your own)."
        )
    );
    let email = match email {
        Some(e) => e,
        None => read_line(ictl_l10n::tr!("Apple ID 邮箱: ", "Apple ID email: "))?,
    };
    if email.is_empty() {
        bail!("{}", ictl_l10n::tr!("没有输入 Apple ID 邮箱", "No Apple ID email entered"));
    }
    let password = read_secret(ictl_l10n::tr!("密码(输入不显示): ", "Password (hidden): "))?;
    if password.is_empty() {
        bail!("{}", ictl_l10n::tr!("没有输入密码", "No password entered"));
    }
    let two_factor = |req: ictl_sign::TwoFactorRequest| -> Result<ictl_sign::TwoFactorAction, String> {
        let sms = !req.trusted_phone_numbers.is_empty();
        let prompt = match req.method {
            ictl_sign::TwoFactorMethod::Sms => ictl_l10n::tr!("短信验证码: ", "SMS code: "),
            ictl_sign::TwoFactorMethod::Device if sms => ictl_l10n::tr!(
                "设备上收到的验证码(输入 sms 改为短信接收): ",
                "Code shown on your device (enter sms to get it by text message): "
            ),
            ictl_sign::TwoFactorMethod::Device => ictl_l10n::tr!("设备上收到的验证码: ", "Code shown on your device: "),
        };
        let code = read_line(prompt).map_err(|e| e.to_string())?;
        if sms && code.eq_ignore_ascii_case("sms") {
            return Ok(ictl_sign::TwoFactorAction::SendSms(req.trusted_phone_numbers[0].id));
        }
        Ok(ictl_sign::TwoFactorAction::SubmitCode(code))
    };
    account_dir(data_dir).login(&email, &password, two_factor).await?;
    println!(
        "{}",
        ictl_l10n::trf!(
            "登录成功，会话已保存到 {}",
            "Signed in, session saved to {}",
            account_dir(data_dir).dir.display()
        )
    );
    Ok(())
}

/// `passcode set|clear` as typed, for the platform this machine is for
pub(crate) async fn passcode(data_dir: &Path, socket: &Path, action: PasscodeAction) -> anyhow::Result<()> {
    match crate::cli_platform() {
        ictl_daemon::protocol::platform::Platform::Android => passcode_for_android(data_dir, socket, action).await,
        ictl_daemon::protocol::platform::Platform::Ios => passcode_for_ios(data_dir, socket, action).await,
    }
}

/// The iOS daemon's configuration with its data root replaced by the Android daemon's, so the passcode is written
/// and removed by the iOS crate's own functions (atomic write, lock, 0600) into the directory the Android daemon
/// reads (`ictl_android_daemon::secrets`). The two name the file alike, which a test pins
fn passcodes_at(data_dir: &Path, android: &ictl_android_daemon::Config) -> ictl_daemon::Config {
    let mut cfg = ictl_daemon::Config::from_env(data_dir);
    cfg.root = android.root.clone();
    cfg
}

/// The PIN Android takes: 4 to 16 digits
fn check_android_pin(pin: &str) -> anyhow::Result<()> {
    if !(4..=16).contains(&pin.len()) || !pin.bytes().all(|b| b.is_ascii_digit()) {
        bail!("{}", ictl_l10n::tr!("只支持 4 到 16 位的纯数字 PIN", "Only a PIN of 4 to 16 digits is supported"));
    }
    Ok(())
}

/// The PIN typed twice: the same both times, and one Android takes. Nothing it says quotes either entry
fn confirm_android_pin(first: &str, second: &str) -> anyhow::Result<String> {
    check_android_pin(first)?;
    if first != second {
        bail!("{}", ictl_l10n::tr!("两次输入不一致，没有保存", "The two entries are not the same, nothing was saved"));
    }
    Ok(first.to_owned())
}

/// `passcode set|clear` for an Android phone. The phone is the one the daemon controls (else the one adb reaches),
/// by the id the daemon names its files with ([`crate::android_target`])
pub(crate) async fn passcode_for_android(data_dir: &Path, socket: &Path, action: PasscodeAction) -> anyhow::Result<()> {
    let android = ictl_android_daemon::Config::from_env(data_dir)?;
    let cfg = passcodes_at(data_dir, &android);
    match action {
        PasscodeAction::Clear { all: true, .. } => {
            cfg.clear_all_passcodes()?;
            println!(
                "{}",
                ictl_l10n::tr!(
                    "已删除所有设备的锁屏密码（iPhone 和 Android 共用同一个目录，两边的都删了），自动解锁关闭。",
                    "Deleted the passcodes of all devices, iPhone and Android alike (they share one directory), auto-unlock is off."
                )
            );
        }
        PasscodeAction::Clear { device, .. } => {
            let (id, label) = crate::android_target::android_target(socket, &android, device.as_deref(), false).await?;
            cfg.clear_passcode(&id.to_string())?;
            println!(
                "{}",
                ictl_l10n::trf!(
                    "已删除 {} 的锁屏密码，这台的自动解锁关闭。",
                    "Deleted the passcode of {}, auto-unlock is off for it.",
                    label
                )
            );
        }
        PasscodeAction::Set { device } => {
            let (id, label) = crate::android_target::android_target(socket, &android, device.as_deref(), true).await?;
            println!("{}", ictl_l10n::trf!("设备：{}", "Device: {}", label));
            println!(
                "{}",
                ictl_l10n::tr!(
                    "自动解锁：锁屏后，MCP 操作前会用这个 PIN 解锁手机。",
                    "Auto-unlock: when the phone is locked, MCP actions use this PIN to unlock it first."
                )
            );
            println!(
                "{}",
                ictl_l10n::tr!(
                    "风险：能登录这台机器、或能调用这个 MCP 的人，都能解锁你的手机。",
                    "Risk: anyone who can log in to this machine or call this MCP server can unlock your phone."
                )
            );
            println!(
                "{}",
                ictl_l10n::tr!(
                    "保护：每按一位都核对；整串输完手机仍锁着，就停用这台的自动解锁，不会累计输错。只支持 4 到 16 位的纯数字 PIN。",
                    "Safeguards: every digit is checked; if the phone is still locked after the whole PIN, auto-unlock is turned off for it, so wrong attempts don't pile up. PIN only, 4–16 digits."
                )
            );
            let first = read_secret(ictl_l10n::tr!("PIN(输入不显示): ", "PIN (hidden): "))?;
            check_android_pin(&first)?;
            let second = read_secret(ictl_l10n::tr!("再输入一次: ", "Enter it again: "))?;
            let pin = confirm_android_pin(&first, &second)?;
            cfg.write_passcode(&id.to_string(), &pin)?;
            println!("{}", ictl_l10n::tr!("已保存（只用于这台设备）。", "Saved (for this device only)."));
        }
    }
    Ok(())
}

/// The same for the setup guide, which has already asked which platform the machine is for: a machine that was Android
/// when this run began and is iOS now (the answer is in the settings file, not yet in the environment) is iOS here
pub(crate) async fn passcode_for_ios(data_dir: &Path, socket: &Path, action: PasscodeAction) -> anyhow::Result<()> {
    let cfg = ictl_daemon::Config::from_env(data_dir);
    match action {
        PasscodeAction::Clear { all: true, .. } => {
            cfg.clear_all_passcodes()?;
            println!(
                "{}",
                ictl_l10n::tr!(
                    "已删除所有设备的锁屏密码，自动解锁关闭。",
                    "Deleted the passcodes of all devices, auto-unlock is off."
                )
            );
        }
        PasscodeAction::Clear { device, .. } => {
            let d = target_device(socket, data_dir, device.as_deref()).await?;
            cfg.clear_passcode(&d.udid)?;
            println!(
                "{}",
                ictl_l10n::trf!(
                    "已删除 {} 的锁屏密码，这台的自动解锁关闭。",
                    "Deleted the passcode of {}, auto-unlock is off for it.",
                    ictl_daemon::core::device_label(&d)
                )
            );
        }
        PasscodeAction::Set { device } => {
            let d = target_device(socket, data_dir, device.as_deref()).await?;
            println!("{}", ictl_l10n::trf!("设备：{}", "Device: {}", ictl_daemon::core::device_label(&d)));
            println!(
                "{}",
                ictl_l10n::tr!(
                    "自动解锁：锁屏后，MCP 操作前会用这个密码解锁手机。",
                    "Auto-unlock: when the phone is locked, MCP actions use this passcode to unlock it first."
                )
            );
            println!(
                "{}",
                ictl_l10n::tr!(
                    "风险：能登录这台机器、或能调用这个 MCP 的人，都能解锁你的手机。",
                    "Risk: anyone who can log in to this machine or call this MCP server can unlock your phone."
                )
            );
            println!(
                "{}",
                ictl_l10n::tr!(
                    "保护：每按一位都核对；整串输完仍锁着就停用自动解锁并推送通知，不会累计输错。只支持纯数字。",
                    "Safeguards: every digit is checked; if the phone is still locked after the whole passcode, auto-unlock is disabled and a notification is sent, so wrong attempts don't pile up. Numeric passcodes only."
                )
            );
            let p = read_secret(ictl_l10n::tr!("锁屏密码(输入不显示): ", "Passcode (hidden): "))?;
            if p.len() < 4 || !p.bytes().all(|b| b.is_ascii_digit()) {
                bail!(
                    "{}",
                    ictl_l10n::tr!(
                        "只支持 4 位以上的纯数字密码",
                        "Only numeric passcodes with 4 or more digits are supported"
                    )
                );
            }
            cfg.write_passcode(&d.udid, &p)?;
            println!(
                "{}",
                ictl_l10n::tr!(
                    "已保存（只用于这台设备）。别忘了在手机上把「自动锁定」从「永不」改回较短时间。",
                    "Saved (for this device only). Remember to set Auto-Lock on the phone back from “Never” to a shorter time."
                )
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn read_secret_restores_echo_on_ok_err_and_panic_and_skips_when_disable_failed() {
        // 1. Normal return restores echo.
        let ops = RefCell::new(Vec::new());
        let got = read_secret_with(
            |arg| {
                ops.borrow_mut().push(arg.to_owned());
                true
            },
            || Ok("secret".into()),
        )
        .unwrap();
        assert_eq!(got, "secret");
        assert_eq!(*ops.borrow(), ["-echo", "echo"]);

        // 2. Error return restores echo.
        let ops = RefCell::new(Vec::new());
        assert!(
            read_secret_with(
                |arg| {
                    ops.borrow_mut().push(arg.to_owned());
                    true
                },
                || anyhow::bail!("eof"),
            )
            .is_err()
        );
        assert_eq!(*ops.borrow(), ["-echo", "echo"]);

        // 3. Panic inside read still restores echo via RAII Drop.
        let ops = RefCell::new(Vec::new());
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = read_secret_with(
                |arg| {
                    ops.borrow_mut().push(arg.to_owned());
                    true
                },
                || -> anyhow::Result<String> { panic!("boom") },
            );
        }));
        assert!(panicked.is_err());
        assert_eq!(*ops.borrow(), ["-echo", "echo"]);

        // 4. If disabling echo failed (no tty), guard does not run `stty echo`.
        let ops = RefCell::new(Vec::new());
        let got = read_secret_with(
            |arg| {
                ops.borrow_mut().push(arg.to_owned());
                false
            },
            || Ok("plain".into()),
        )
        .unwrap();
        assert_eq!(got, "plain");
        assert_eq!(*ops.borrow(), ["-echo"]);
    }

    fn android_at(root: &Path) -> ictl_android_daemon::Config {
        let mut android = ictl_android_daemon::Config::from_env_with(root, Ok(None)).unwrap();
        android.root = root.join("android-root");
        android
    }

    #[test]
    fn android_and_ios_name_the_passcode_file_alike() {
        use ictl_android::identity::DeviceId;
        use ictl_android_daemon::secrets::Secrets;
        let tmp = tempfile::tempdir().unwrap();
        let android = android_at(tmp.path());
        let cfg = passcodes_at(tmp.path(), &android);
        assert_eq!(cfg.root, android.root);
        let secrets = Secrets::new(&android.root);
        for id in ["0A1B2C3D4E5F", "0a1b2c3d4e5f", "emulator:ictl-ci"] {
            assert_eq!(cfg.passcode_file_for(id), secrets.passcode_file(&DeviceId::parse(id).unwrap()), "{id}");
        }
    }

    #[test]
    fn written_passcode_is_read_by_the_daemon() {
        use ictl_android::identity::DeviceId;
        use ictl_android_daemon::secrets::Secrets;
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let android = android_at(tmp.path());
        let cfg = passcodes_at(tmp.path(), &android);
        let secrets = Secrets::new(&android.root);
        for id in ["0A1B2C3D4E5F", "emulator:ictl-ci"] {
            let device = DeviceId::parse(id).unwrap();
            cfg.write_passcode(&device.to_string(), "1234").unwrap();
            assert_eq!(secrets.read_passcode(&device).unwrap().as_deref(), Some("1234"), "{id}");
            let mode = std::fs::metadata(secrets.passcode_file(&device)).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600, "{id}");
        }
        // clearing one leaves the other; clearing all leaves none
        cfg.clear_passcode("0A1B2C3D4E5F").unwrap();
        assert!(!secrets.has_passcode(&DeviceId::parse("0A1B2C3D4E5F").unwrap()));
        assert!(secrets.has_passcode(&DeviceId::parse("emulator:ictl-ci").unwrap()));
        cfg.clear_all_passcodes().unwrap();
        assert!(!secrets.has_passcode(&DeviceId::parse("emulator:ictl-ci").unwrap()));
    }

    #[test]
    fn an_android_pin_is_4_to_16_digits_typed_twice_alike() {
        for ok in ["1234", "0471", "1234567890123456"] {
            assert_eq!(confirm_android_pin(ok, ok).unwrap(), ok);
        }
        for bad in ["", "123", "12345678901234567", "12a4", "12 34", "１２３４"] {
            assert!(check_android_pin(bad).is_err(), "{bad:?}");
            assert!(confirm_android_pin(bad, bad).is_err(), "{bad:?}");
        }
        let err = confirm_android_pin("1234", "9999").unwrap_err().to_string();
        assert!(!err.contains("1234") && !err.contains("9999"), "{err}");
    }
}
