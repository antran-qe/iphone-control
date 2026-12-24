---
description: "Configure optional passcode auto-unlock on real iPhones, iPads and Android phones with per-digit verification, single-failure lockout, and security considerations."
---

# Auto-unlock

Off by default. This page starts with iPhone and iPad; Android phones follow different rules, see [Android phones](#android) at the end. When enabled, MCP actions unlock the phone with your saved passcode if it is locked, and so do the read-only screenshot, element-list and `iphone_wait_for` tools. Native control (iOS 27 and later) follows the same rules as WDA; a device on WDA isn't unlocked while WDA is unavailable.

::: danger Understand the risk first
The passcode is stored **in plain text** in the data directory. Anyone who can log in to the host, read backups of the data directory, or call this MCP server can unlock your phone. Only enable it on a host you fully control, preferably with a phone dedicated to automation.
:::

## Enable

The first-run guide of `iphone-control` offers it as an optional step; later, run `iphone-control setup --reconfigure` and pick Auto-unlock passcode. Or use the command directly:

```bash
iphone-control passcode set
```

The passcode is saved for the device the daemon is controlling; for another one add `--device <UDID or name>`. Numeric passcodes of 4 or more digits only. To disable:

```bash
iphone-control passcode clear           # the controlled device; --device for another
iphone-control passcode clear --all     # all devices
```

## Several devices

Passcodes are **kept per device** (`secrets/passcodes/<UDID>` in the data directory), so one device's passcode is never typed into another; a device without one needs a person to unlock it. The `devices` command (or the `iphone_list_devices` tool) shows which devices have one.

Older versions kept a single passcode (`secrets/passcode`) without knowing which device it belonged to. Automatic migration requires a single instance, one phone connected over USB and no Wi-Fi grant for another phone. A migration already staged for that UDID can resume. If ownership is uncertain, the old file is kept. Use `passcode set --device <UDID>` to configure the intended phone.

## Safeguards

![Auto-unlock safety guardrail flow: check this device's disabled record and BFU first, load per-UDID passcode, write the device's record before digit 2, verify every digit, and disable this device on failure or crash](/diagrams/auto-unlock-en-light.svg){.light-only}
![Auto-unlock safety guardrail flow: check this device's disabled record and BFU first, load per-UDID passcode, write the device's record before digit 2, verify every digit, and disable this device on failure or crash](/diagrams/auto-unlock-en-dark.svg){.dark-only}

- After every digit it checks how many digits the passcode field shows and stops at once if they don't match (an incomplete entry is not a wrong attempt); only a first digit that didn't register is retried, up to 3 rounds.
- If the phone is still locked after the full passcode, auto-unlock is **disabled immediately** and you are notified. It never tries a second time, so it can't pile up wrong attempts and trigger data erasure.
- From the second digit on, a stop record for this device is written first (`secrets/unlock-disabled/<UDID>` in the data directory) and removed only once the phone is confirmed unlocked or the entry is confirmed incomplete. So an error during entry, the process being killed or the host losing power also leaves auto-unlock disabled.
- The stop records are **per device**: a failure on one device disables auto-unlock on that one only; the others keep unlocking.
- The first unlock after a reboot (BFU) always needs a person.
- A phone charging on its side goes into **StandBy**, which doesn't bring up the passcode keypad, so auto-unlock fails. Turn it off under *Settings → StandBy* when you use auto-unlock.

## Re-enable after it was disabled

Unlock the phone by hand first. If the passcode was wrong (for example, you changed it), save the new one and reset:

```bash
iphone-control passcode set
iphone-control unlock-reset
```

If it stopped because of an error during entry or a killed process, the passcode may be fine; once you've checked, `unlock-reset` alone is enough. `unlock-reset` doesn't check the passcode, and `passcode set` and `passcode clear` don't lift the stop. Don't delete files in the data directory to get going again: that removes this safeguard.

`unlock-reset` re-enables the device the daemon controls; for another one add `--device <UDID>` (it must be connected; a UDID only, not a name, since names change: see `iphone-control devices`). It is refused while the daemon is busy with the device (it may be entering the passcode): run it again in a moment. AI tasks can't run it. A daemon of 0.3.2 or earlier refuses the new `unlock-reset`: upgrade the daemon first.

When you upgrade from 0.3.2 or earlier and the old version had disabled auto-unlock, it didn't record which device failed, so after the upgrade **every device stays disabled**: check each one's passcode and run `unlock-reset` for each (`doctor` says so). Once every device with a saved passcode is re-enabled, the old version's flag is removed, and devices connected later aren't affected.

## Android phones {#android}

Android phones and emulators can be unlocked too. It is off by default, the passcode is kept in plain text (the warning above applies), and the rules are narrower than on an iPhone:

- **PIN only (4 to 16 digits).** Password and pattern locks are refused and nothing is typed: unlock those by hand. Fingerprint and face are never used; a lock screen that shows only the fingerprint prompt is passed by opening the PIN pad first.
- **Save it:** `iphone-control passcode set`, hidden and typed twice. The prompt shows the phone's model and its id with most of it masked, so you can check it is the right phone. With several phones connected, add `--device <id>`; the id is the phone's `ro.serialno`, or `emulator:<AVD name>` for an emulator; without `--device` and with several connected, the command refuses and lists the ids to pick from. `passcode clear [--device <id>]` removes one device's passcode and `passcode clear --all` removes **every device's**, iPhone and Android alike. On Android, `setup` (and `setup --reconfigure`) has an optional passcode step too, which defaults to no.
- **Where it lives:** the same directory and rules as on an iPhone: the passcode in `secrets/passcodes/<device id>` (plain text, mode 0600) and each device's stop record in `secrets/unlock-disabled/<device id>`.
- **How it unlocks:** it wakes the phone, swipes up from mid-screen to open the PIN pad, sends each digit as its own key press and checks the dots in the PIN field after every one. The stop record is written before the second digit, Enter is pressed once after the whole code, and it never retries.
- **Any doubt turns it off:** the pad closing midway, an entry that can't be read, the last digit not showing up, an extra dot appearing or a wrong code turns auto-unlock off for **that phone** until you run `iphone-control unlock-reset [--device <id>]`; after a failure it doesn't try again for 30 s. A digit confirmed lost before the whole code was sent is cleaned up and does not count as a failed try or turn it off.
- **Always needs a person:** a phone that hasn't been unlocked since it booted (BFU), and a phone in lockout ("try again in ...").
- The tool's answer says the phone was locked and was unlocked first, and how long that took. `doctor` shows ✅ saved / ❌ off after a failure (run `unlock-reset`) / ℹ️ the phone has a passcode (save it with `passcode set`).
- **Notifications:** when auto-unlock turns itself off for an Android phone, you get an `unlock` alert (see [Notifications](./notifications#android)), as on iPhone.
- **What is supported:** only SystemUI's standard PIN screen, tested on a Pixel running Android 16. Lock screens customised by other makers may be refused; unlock those by hand.

Getting going again after it was turned off works as above: unlock by hand, run `passcode set` if the passcode changed, then `unlock-reset`.

::: tip Don't need auto-unlock?
Set *Settings → Display & Brightness → Auto-Lock* to *Never* on the phone, and it won't lock by itself.
:::
