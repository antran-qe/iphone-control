//! The real executable on an Android machine (`ICTL_PLATFORM=android`): the commands that only mean something for an
//! iPhone or iPad stop at once, and nothing is written.

use std::path::Path;
use std::process::{Command, Output, Stdio};

fn run(root: &Path, platform: Option<&str>, args: &[&str]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_iphone-control"));
    cmd.args(args)
        .env_clear()
        .env("HOME", root.join("home"))
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("XDG_DATA_HOME", root.join("data"))
        .env("XDG_RUNTIME_DIR", root.join("runtime"))
        .env("ICTL_DATA_DIR", root.join("data"))
        .env("ICTL_SOCKET", root.join("ctl.sock"))
        .env("IPHONE_CONTROL_LANG", "en")
        .stdin(Stdio::null());
    if let Some(p) = platform {
        cmd.env("ICTL_PLATFORM", p);
    }
    cmd.output().unwrap()
}

fn files_under(dir: &Path) -> Vec<std::path::PathBuf> {
    let mut found = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else { return found };
    for entry in entries.flatten() {
        let path = entry.path();
        found.push(path.clone());
        if path.is_dir() {
            found.extend(files_under(&path));
        }
    }
    found
}

#[test]
fn ios_only_commands_refuse_on_android_before_doing_anything() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    for (name, args) in [
        ("login", &["login", "someone@example.com"][..]),
        ("login", &["login", "--reprovision-anisette"]),
        ("sign", &["sign"]),
        ("resign", &["resign", "--force"]),
        ("passcode", &["passcode", "set"]),
        ("passcode", &["passcode", "clear", "--all"]),
        ("unlock-reset", &["unlock-reset"]),
        ("wifi", &["wifi", "on"]),
        ("wda-bridge", &["wda-bridge"]),
    ] {
        let out = run(root, Some("android"), args);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(2), "{args:?}: {stderr}");
        assert_eq!(
            stderr,
            format!("This command is for iPhone/iPad only: {name}\nAndroid support for it comes in a later version.\n"),
            "{args:?}"
        );
        assert!(out.stdout.is_empty(), "{args:?}");
    }
    assert_eq!(files_under(root), Vec::<std::path::PathBuf>::new(), "nothing was written, not even a directory");
}

/// Chinese first, as everywhere; and the same commands are not refused on iOS (they go on and fail on the missing
/// daemon, not with this). `doctor` is not refused on Android either: the Android daemon answers it
#[test]
fn the_refusal_is_in_the_language_and_ios_is_not_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_iphone-control"));
    let out = cmd
        .args(["passcode", "clear", "--all"])
        .env_clear()
        .env("HOME", tmp.path().join("home"))
        .env("XDG_CONFIG_HOME", tmp.path().join("config"))
        .env("ICTL_PLATFORM", "android")
        .env("IPHONE_CONTROL_LANG", "zh")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        "这条命令只用于 iPhone/iPad：passcode\nAndroid 的对应功能会在以后的版本提供。\n"
    );
    for platform in [None, Some("ios"), Some("android")] {
        let out = run(tmp.path(), platform, &["doctor"]);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_ne!(out.status.code(), Some(2), "{stderr}");
        assert!(!stderr.contains("iPhone/iPad only"), "{stderr}");
    }
}
