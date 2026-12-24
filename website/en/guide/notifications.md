---
description: "Configure Telegram, Bark or Slack alerts for iPhone and Android: offline devices, post-reboot unlock prompts, WebDriverAgent re-sign failures, adb authorization, a downed agent, and daemon restarts."
---

# Notifications

The daemon notifies you when the phone needs attention, through whichever channels are configured: Telegram, Bark or Slack, on iPhone and Android alike.

The notifications below about re-signing, the Apple ID, the signing certificate and WDA only come for devices on WDA; native control on iOS 27 and later has none of them.

## When (iPhone and iPad)

The Android events are in [their own section](#android) below.

| Event | Applies to | Dedup / cooldown | Recovery alert | What to do |
|---|---|---|---|---|
| **Re-signing failed** (`resign`) | WDA only | Once per 20 h | — | Check the error in `status`; run `login` if the session expired |
| **Apple ID session expired** (`session`, checked daily; transient network/Anisette glitches retry automatically and recheck in 1 h without alerting) | WDA only | Once per 20 h | — | Run `iphone-control login` |
| **Passcode needed after reboot** (`pin`, Enable UI Automation) | WDA only | Once until recovered | ✅ WDA recovered (`pin-recovered`) | Enter the passcode on the phone |
| **Signing certificate replaced** (`cert`, new cert created or old one revoked) | WDA only | Every time | — | Local devices auto re-sign when WDA refuses to start; re-sign on other machines or sideloading tools ([FAQ](../troubleshoot/faq#cert)) |
| **Auto-unlock disabled** (`unlock`) | iPhone/iPad (the same alert on Android is [below](#android)) | Once per device (it isn't tried there again until `unlock-reset`) | — | Unlock manually and verify the passcode ([Auto-unlock](./auto-unlock)) |
| **Wi-Fi connection blocked** (`wifi-identity`) | Wi-Fi | Once until re-paired / re-enrolled over USB | — | The wireless TLS public key or handshake signature did not match the pairing record, so Wi-Fi access for this device was blocked; check the LAN, then re-pair over USB and run `wifi on` again |
| **Phone offline** (`offline`, default 10 min; Wi-Fi offline also uses `offline`, with Wi-Fi-specific wording) | All | Once until back online | ✅ Back online (`online`) | USB: check cable, charging limit and host; Wi-Fi: the phone may be asleep or off the network — wake it or reconnect USB |
| **Daemon unexpected exit / watchdog restart** (`daemon`) | All | **30 min cooldown** (persisted in `run-state.json`; summarizes suppressed restarts and 1 h total after cooldown) | — | Inspect `status` or `logs/daemon.log`; clean stops, manual `service restart` and updates never trigger it |
| **AI task waiting for you** (`task-waiting`) | All | Each question once | — | Open the control page and approve or reject; the task waits until you answer. Only the task's title and the action it asks for are sent, each cut to 80 characters |

Except for `daemon` (persisted in `run-state.json`), dedup records live in memory and reset when the daemon restarts. Device-scoped alert titles include the device's name from *Settings › General › About* (e.g. "My iPhone offline for 10 minutes"); see [Several devices](./multi-device).

## Setting up

The easiest way is the guide: the first run of `iphone-control` asks, and later `iphone-control setup --reconfigure` with Notifications. Pick Bark, Telegram or Slack and enter the key, token or webhook URL (shown as hidden input); it sends a test message and restarts the daemon so the settings apply. The step is there on both iPhone and Android. Picking one channel clears the others from the file; if you fill in several by hand, the daemon sends to every one that is filled in.

You can also put them in the [settings file](./configuration#settings-file), `~/.config/iphone-control/env`, and run `iphone-control service restart`.

## Bark

```ini
BARK_SERVER=https://api.day.app   # or your own Bark server
BARK_KEY=your-key
```

## Slack

An Incoming Webhook posts to one Slack channel, no bot token or scopes needed.

1. Open [api.slack.com/apps](https://api.slack.com/apps), choose **Create New App**, then **From scratch**, name it (for example "iphone-control") and pick your workspace.
2. Under **Incoming Webhooks**, switch **Activate Incoming Webhooks** on, then **Add New Webhook to Workspace** and pick the channel.
3. Copy the **Webhook URL** and paste it into `iphone-control setup --reconfigure` (Notifications, Slack). The prompt hides what you type and accepts only a URL that starts with `https://hooks.slack.com/`; press Enter on its own to give up.

Or write it into the [settings file](./configuration#settings-file) yourself and run `iphone-control service restart`:

```ini
SLACK_WEBHOOK_URL=https://hooks.slack.com/services/T000/B000/XXXX   # placeholder; use your own webhook (a secret)
```

::: warning The webhook URL is a secret
Anyone who has it can post to that channel. It lives only in the settings file (`~/.config/iphone-control/env`, mode 0600), is never printed (not in `status`, `doctor`, logs or error messages; a failed send is logged without it) and is hidden from the console's AI agents. If it leaks, revoke it under **Incoming Webhooks** in your Slack app and add a new one.
:::

A message is the title in bold and the body under it. `&`, `<` and `>` are escaped, so text such as a task's name can't turn into a link or a mention.

## Telegram

```ini
TG_BOT_TOKEN=123456:ABC...
TG_CHAT_ID=your-chat-id
```

## Android

The Android daemon sends its own alerts through the same channels. Each one names the device by its model (for example "Pixel 8a") or, for an emulator, its AVD name, never by its serial number. With no channel configured, an alert is only written to the daemon's log.

| Event | When | Dedup / cooldown | Recovery alert | What to do |
|---|---|---|---|---|
| **Phone offline** (`offline`) | The device under test (the one controlled last) has been unusable for `OFFLINE_ALERT_MIN` minutes (default 10, `0` turns it off), even if the daemon has switched to another device meanwhile. If no device has been controlled since the daemon started for that long, you get one alert instead: "no Android device" when adb lists none at all, or "no Android device controlled" when devices are there but none is controlled (see below) | Once until back online | ✅ Reconnected (`online`) | Check the USB cable or wireless debugging and whether the phone ran out of battery |
| **Auto-unlock turned off** (`unlock`) | The saved PIN left the phone locked, or something went wrong while entering it so it's unclear whether it was submitted | Once per device (until `unlock-reset`) | — | Unlock by hand, check the PIN with `iphone-control passcode set`, then `iphone-control unlock-reset` ([Auto-unlock](./auto-unlock)) |
| **adb needs trust** (`trust`) | No device can be used and one is waiting for its USB debugging to be allowed ("unauthorized") | Once until it is trusted | — | Tap **Allow** on the phone; turn on "Disable adb authorization timeout" in Developer options so it doesn't ask again |
| **Agent down** (`agent`) | The UiAutomator2 agent didn't get ready after 3 starts in a row on the same device (about 3 to 4 minutes with the waits between starts); the message carries the last error | Once until the agent is back | ✅ Agent back (`agent-back`) | Run `iphone-control doctor`; the daemon keeps trying |
| **Daemon restarted** (`daemon`) | The daemon before this one ended without a clean stop (crash, killed, power loss) | **30 min cooldown**, kept on disk in `android-run-state.json` in the instance's data directory; suppressed restarts are summarized | — | Look at `status` or `logs/daemon.log`; clean stops, manual `service restart` and updates never trigger it |
| **AI task waiting for you** (`task-waiting`) | A task asked for confirmation and nobody answered | Each question once | — | Open the control page and approve or reject; the task waits until you do |

Details:

- **Offline, with several phones.** The device under test stays the one that went away even when the daemon now controls another phone; the alert then says which device the agent uses instead. When that phone comes back, "reconnected" is only sent if the offline alert was, and it says if the daemon keeps controlling the other phone (it doesn't switch back by itself; run `iphone-control select` to go back). A drop shorter than the limit is never told. Known gap: if you select or pin a device that never shows up after one was under test, there is no alert for it yet.
- **No device controlled since the start.** When adb lists no device at all, the alert says no Android device was found and to check the USB cable and USB debugging. When devices are there (usable or not) but the daemon controls none of them, for example the pinned or selected phone isn't there while another is, or every device belongs to another instance, the alert says devices were found but none is controlled, adds the daemon's state when it says why (such as which instance holds the device), and points to `iphone-control status` and `iphone-control select`. Two cases send neither: a phone waiting for its USB debugging to be allowed (the `trust` alert covers it), and the default instance next to named instances with no device selected for it, which waits by design while the devices work in the named instances. Either way it's sent once, and "reconnected" follows when a device is first controlled.
- **Agent down.** The count restarts when the agent gets ready or the daemon controls another device. A start that failed only because another process held the device's maintenance lease isn't counted. In the error the alert carries, the device's serial (and an emulator's `emulator-5554`-style address) is replaced with its name.
- **Waiting task.** Only the task's title and the action it asks for are sent, each cut to 80 characters, never the details.
- Dedup records live in memory, except the restart marker above.

## Test

```bash
iphone-control notify-test           # one per event type, titled "[test]" (or "[测试]" in Chinese)
iphone-control notify-test offline   # one type
```

The types follow the platform you control. iPhone: `resign`, `session`, `pin`, `pin-recovered`, `unlock`, `offline`, `online`, `cert`, `daemon`, `task-waiting`. Android: `offline`, `online`, `unlock`, `trust`, `agent`, `agent-back`, `daemon`, `task-waiting`. With no channel configured the command says so and sends nothing; `iphone-control status` shows whether notifications are configured, on Android too.

::: info No notification if the daemon isn't restarted or the host is down
Notifications come from the daemon. When the background service restarts it after a crash or watchdog exit, the new process sends a restart alert; if no service restarts it, or the host itself goes down, watching the host still needs separate monitoring, which this project doesn't provide.
:::
