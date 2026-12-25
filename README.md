<div align="center">
  <a href="https://github.com/antran-qe/iphone-control">
    <img src="docs/images/banner.svg" alt="iphone-control: Let AI agents operate real iPhones, iPads and Android phones over USB or Wi-Fi" width="100%">
  </a>

  <h3>Give your AI agent a real iPhone or Android phone.</h3>

  <p>
    One Rust binary for Linux and macOS. Controls iPhones, iPads, Android phones and emulators over USB or Wi-Fi.<br>
    No Xcode, no paid developer account, no jailbreak. From iOS 27 on, no Apple ID either.
  </p>

  <p>
    <a href="https://github.com/antran-qe/iphone-control/releases/latest"><img src="https://img.shields.io/github/v/release/antran-qe/iphone-control?style=flat&labelColor=17150F&color=F04A1E" alt="Release"></a>
    <img src="https://img.shields.io/badge/iOS-27%2B%20recommended%20%C2%B7%2017%2B%20supported-2A251B?style=flat&labelColor=17150F&logo=apple&logoColor=FCF7EC" alt="iOS: 27+ recommended, 17+ supported">
    <img src="https://img.shields.io/badge/Android-adb%20%C2%B7%20real%20phones%20and%20emulators-2A251B?style=flat&labelColor=17150F&logo=android&logoColor=FCF7EC" alt="Android: real phones and emulators through adb">
    <img src="https://img.shields.io/badge/platform-Linux%20%C2%B7%20macOS-5C564A?style=flat&labelColor=17150F" alt="Platform: Linux and macOS">
    <a href="LICENSE"><img src="https://img.shields.io/github/license/antran-qe/iphone-control?style=flat&labelColor=17150F&color=F6C445" alt="License"></a>
  </p>

  <p>
    <a href="#quick-start"><strong>Quick Start</strong></a> ·
    <a href="#android">Android</a> ·
    <a href="https://github.com/antran-qe/iphone-control/blob/main/website/en/guide/getting-started.md"><strong>Documentation</strong></a> ·
    <a href="https://github.com/antran-qe/iphone-control/releases">Releases</a> ·
    <a href="https://github.com/antran-qe/iphone-control/issues">Issues</a> ·
    <a href="README.zh-CN.md">简体中文</a>
  </p>
</div>

> [!NOTE]
> This is a fork of [Derrors/iphone-control](https://github.com/Derrors/iphone-control) that adds Android: real phones and emulators, through adb and the UiAutomator2 agent, with the same MCP tools, CLI, control page, tasks and alerts. iPhone and iPad work as upstream, which this fork follows (now upstream 0.5.5). Releases, install and updates come from this repository.

https://github.com/user-attachments/assets/c30c1eff-f016-4837-b8bc-9b90bc41b01a

<p align="center"><sub>Claude Code on Linux drives an iPhone 15 Pro Max (iOS 27, native control) over Wi-Fi. It searches Maps, is redirected mid-run with <code>say</code>, edits an alarm, and stops for human approval before deleting it.</sub></p>

## Highlights

<p align="center">
  <img src="docs/images/features.svg" alt="Device control (core): native on iOS 27+, USB &amp; Wi-Fi control, 18 MCP tools &amp; batch, multi-device &amp; parallel, human in control, runs unattended. Access: on this machine, remotely. Control page (optional): 60 fps control page" width="900">
</p>

- **Nothing to install on the phone (iOS 27+).** The phone is controlled natively: its accessibility service reads the screen, HID sends touches and keys, and CoreDevice launches apps. It is ready in seconds. iOS 17–26 uses WebDriverAgent, which is signed with a free Apple ID and re-signed automatically before it expires.
- **USB or Wi-Fi.** Run `wifi on` once over USB, then unplug. The same MCP session continues over Wi-Fi within seconds.
- **Android too.** Real Android phones and emulators, through adb and the UiAutomator2 agent: the same 18 tools, tasks, control page, auto-unlock (PIN), alerts and Wi-Fi (`adb tcpip`). Nothing to sign and no Apple ID; `setup` downloads the agent and checks its SHA-256. See [Android](#android).
- **Built for agents.** There are 18 MCP tools. Elements can be tapped by their text, and typed text is read back to check it. Any action can return the settled screen. `iphone_batch` runs up to 20 steps in one call.
- **A person stays in charge.** You can pause, take over or redirect a running task. The agent has to wait for your approval before it pays, deletes or sends anything, and it can't approve its own task.
- **Runs unattended.** It recovers from replugs, reboots, lost connections and USB/Wi-Fi handoffs. It can send Telegram, Bark or Slack alerts and run a health check on every layer (`doctor`).
- **Scales out.** Switch between devices, or give each device its own named instance so several agents work at the same time.
- **Optional control page.** Watch the live screen in a browser, at about 60 fps of the phone's own hardware video on iOS 27+. You can tap on it, hand tasks to a local Claude Code or Codex, and serve MCP over HTTPS to other machines.

## How it compares

| | **iphone-control** | Appium / Xcode WDA | iPhone Mirroring tools | Simulator / `devicectl` |
| --- | :---: | :---: | :---: | :---: |
| Runs on Linux | ✅ | ❌ macOS to build WDA | ❌ | ❌ |
| No Xcode or paid account | ✅ | ❌ | ✅ | ❌ |
| Nothing installed on the phone | ✅ iOS 27+ | ❌ | ✅ | — |
| Real device over USB and Wi-Fi | ✅ | USB, mostly | Wi-Fi | `devicectl` only |
| Several devices in parallel | ✅ | ⚠️ heavy setup | ❌ | Simulators only |
| Live view and redirecting the agent mid-run | ✅ | ❌ | ⚠️ takes over the desktop | ❌ |
| Unattended self-recovery | ✅ | ❌ | ❌ | ❌ |

More in [Use cases & comparison](https://github.com/antran-qe/iphone-control/blob/main/website/en/guide/use-cases.md).

## How it works

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="website/public/architecture-dark.svg">
    <img src="website/public/architecture-light.svg" alt="Architecture: AI clients use iphone-control mcp over stdio, and the optional control page serves browsers and remote agents over HTTPS; both talk to the daemon over a Unix socket. The daemon is the core: it drives the iPhone or iPad over USB or Wi-Fi, natively on iOS 27 and later and through WebDriverAgent on iOS 17–26, and keeps running with the control page closed" width="900">
  </picture>
</p>

A background daemon owns the phone. AI clients on the same machine connect over stdio (`iphone-control mcp`). Other machines connect over HTTP MCP through the optional control page, or with `mcp --url`. The daemon keeps running when the control page is closed.

> [!TIP]
> **Use iOS 27 or later if you can.** You skip the Apple ID sign-in and signing, and there is no "Enable UI Automation" passcode after a reboot.

## Quick Start

You need an iPhone or iPad on iOS 17 or later, or an Android phone or emulator ([Android](#android)), and a cable that carries **data**. You also need a Mac (macOS 11+) or a Linux machine (x86_64 or arm64). On iOS 26 and earlier you also need a free Apple ID; use one made just for this.

**1. Install**

```bash
# macOS or Linux: signed installer (verifies the Ed25519 manifest and SHA-256)
curl -fsSLo iphone-control-install.sh https://github.com/antran-qe/iphone-control/releases/latest/download/install.sh && sh iphone-control-install.sh
```

<details>
<summary>Installer details</summary>

- The installer downloads the build for your machine and verifies it, which needs Python 3 and OpenSSL 3. It installs to `~/.local/bin` and registers a per-user service (launchd on macOS, systemd on Linux). Run it as your regular user, never with `sudo`.
- It also puts the Android agent's two official APK files (unmodified) in `~/.local/share/iphone-control/android-agent/`.
- Upgrade with `iphone-control update`, which installs this fork's signed releases. Uninstall with `sh iphone-control-install.sh --uninstall`; your data is kept.
- Linux needs the system `usbmuxd` for iPhones (`sudo apt install usbmuxd`), and `adb` for Android (`sudo apt install adb`).
- Intel Mac builds are cross-compiled and have been tested under Rosetta only.
- Already have upstream's iphone-control installed (Homebrew or its `install.sh`)? Uninstall it first: both use the same command name and background service.

</details>

**2. Plug in the phone and run setup**

```bash
iphone-control
```

The guide asks whether you control an iPhone or an Android device, then walks you through pairing, Developer Mode, the background service and registering with Claude Code and Codex. On iOS 26 and earlier it also signs WebDriverAgent. For Android, see [below](#android). Auto-unlock, alerts and Wi-Fi are optional steps. After the first run, the same command shows the status.

**3. Ask your agent**

> *"Open Settings → Battery, tell me the three apps that used the most battery in the last 24 hours, then go back to the Home Screen."*

**Optional extras**

- **Go wireless:** run `iphone-control wifi on` with the phone plugged in, then unplug (iPhone and Android).
- **Claude Code plugin:** `/plugin install iphone-control --marketplace antran-qe/iphone-control`. It installs the bundled [Agent Skill](skills/iphone-control/SKILL.md).
- **Control page:** run `iphone-control viewer`, open http://127.0.0.1:8200 and log in with the link from `iphone-control viewer token`. See [Viewer and remote use](https://github.com/antran-qe/iphone-control/blob/main/website/en/guide/remote.md).

## Android

You need `adb` on this computer (`brew install --cask android-platform-tools` on macOS, `sudo apt install adb` on Linux) and an Android phone with USB debugging on, or an emulator. Tested on a Pixel with Android 16 and emulators with API 30, 34 and 36.

1. Plug the phone in and allow USB debugging on it, so `adb devices` lists it as `device`.
2. Run `iphone-control` (or `iphone-control setup`) and choose **Android**. When the agent's APK files are missing, setup offers to download the official ones (about 18 MB, from appium/appium-uiautomator2-server) and keeps them only if their SHA-256 matches. The agent is installed on the phone the first time it is needed.
3. Ask your agent, as with an iPhone. The tools keep their `iphone_*` names; on Android the agent is told so, apps are package ids (`com.android.settings`), and `iphone_press_button` also takes `back` and `recents`.

| Need | Command |
| --- | --- |
| Check adb, the agent, the phone's settings | `iphone-control doctor` |
| Control it over Wi-Fi (real phones, same network) | `iphone-control wifi on` with the cable in, then unplug; `wifi off` closes port 5555 again |
| One more phone or emulator, in parallel | `iphone-control instance add <name> --platform android --device <serial or emulator:<AVD name>>` |
| Unlock a locked phone with its PIN before acting (off by default) | `iphone-control passcode set` |

A device's id is its serial (`ro.serialno`); an emulator's is `emulator:<AVD name>`, not `emulator-5554`. More: [Wi-Fi](docs/android-wifi.md) · [instances](https://github.com/antran-qe/iphone-control/blob/main/website/en/guide/instances.md) · [auto-unlock](https://github.com/antran-qe/iphone-control/blob/main/website/en/guide/auto-unlock.md) · [alerts](https://github.com/antran-qe/iphone-control/blob/main/website/en/guide/notifications.md).

Limits: only the stock PIN lock screen is unlocked (pattern and password are refused); a maker's own lock screens and permission dialogs may need you; there is no Web Inspector and the control page shows the agent's MJPEG picture, not hardware video.

## MCP tools

| Group | Tools |
| --- | --- |
| Look | `iphone_status` · `iphone_screenshot` (with region zoom) · `iphone_list_elements` · `iphone_wait_for` |
| Act | `iphone_tap` · `iphone_tap_element` · `iphone_swipe` · `iphone_long_press` · `iphone_type_text` · `iphone_press_button` |
| Apps | `iphone_list_apps` · `iphone_launch_app` · `iphone_terminate_app` · `iphone_open_url` |
| Flow | `iphone_batch` (up to 20 steps) · `iphone_scroll_collect` |
| Devices | `iphone_list_devices` · `iphone_select_device` |

Action tools accept `then: "elements" | "screenshot"` and return the screen once it has settled. Screenshot pixels are the same as tap coordinates. Setting `IPHONE_CONTROL_DEV_TOOLS=1` adds six [developer tools](docs/tools.md#developer-tools-opt-in): logs, crash reports, installing and removing apps, and Web Inspector. Read the [security notes](SECURITY.md#developer-tools) first. Full reference: [docs/tools.md](docs/tools.md).

## Common commands

| Command | Purpose |
| --- | --- |
| `iphone-control` | First-run setup, then status |
| `iphone-control doctor` | Check every layer and suggest a fix for each failure |
| `iphone-control devices` / `select` | List devices and switch between them |
| `iphone-control wifi on` | Allow wireless control (run once over USB) |
| `iphone-control instance add` | Add an isolated instance for one more device |
| `iphone-control viewer` | Start the browser control page and remote MCP |
| `iphone-control task run -- <cmd>` | Run another agent platform as a task you can follow |
| `iphone-control update` | Check for and install a signed update |

All commands are in the [CLI reference](https://github.com/antran-qe/iphone-control/blob/main/website/en/guide/cli.md). Settings live in `~/.config/iphone-control/env` ([configuration](https://github.com/antran-qe/iphone-control/blob/main/website/en/guide/configuration.md)). State lives in `~/.local/share/iphone-control`; back it up, and never commit or share it.

## Documentation

[Getting started](https://github.com/antran-qe/iphone-control/blob/main/website/en/guide/getting-started.md) ·
[AI clients](https://github.com/antran-qe/iphone-control/blob/main/website/en/guide/mcp-clients.md) ·
[Tools](https://github.com/antran-qe/iphone-control/blob/main/website/en/guide/tools.md) ·
[Several devices](https://github.com/antran-qe/iphone-control/blob/main/website/en/guide/instances.md) ·
[Auto-unlock](https://github.com/antran-qe/iphone-control/blob/main/website/en/guide/auto-unlock.md) ·
[Notifications](https://github.com/antran-qe/iphone-control/blob/main/website/en/guide/notifications.md) ·
[macOS](https://github.com/antran-qe/iphone-control/blob/main/website/en/deploy/macos.md) ·
[Build from source](https://github.com/antran-qe/iphone-control/blob/main/website/en/deploy/source.md) ·
[FAQ](https://github.com/antran-qe/iphone-control/blob/main/website/en/troubleshoot/faq.md) ·
[Limitations](https://github.com/antran-qe/iphone-control/blob/main/website/en/guide/what-is-iphone-control.md#limitations)

For developers: [Architecture](docs/architecture.md) · [Decisions](docs/decisions.md) · [Changelog](CHANGELOG.md) · [Contributing](CONTRIBUTING.md). The architecture and design documents are in Chinese for now.

> [!WARNING]
> iphone-control gives an agent full control of your phone. Keep tool-call confirmation on in your MCP client, and use it only with devices and accounts you own. Read [SECURITY.md](SECURITY.md) before you turn on auto-unlock. This project is not affiliated with Apple.

## Acknowledgements

Built on [idevice](https://github.com/jkcoxson/idevice), [Impactor](https://github.com/claration/impactor) and [WebDriverAgent](https://github.com/appium/WebDriverAgent).

## License

[MIT](LICENSE). Third-party components and their licenses are listed in [THIRD_PARTY.md](THIRD_PARTY.md).
