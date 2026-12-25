# Android over Wi-Fi

An Android phone can be controlled over Wi-Fi with `adb tcpip`: turn Wi-Fi control on once with the cable in, then unplug it. The session carries on, and several phones can each have an instance of their own without needing a USB port each. This page is for Android phones; for iPhone and iPad see [Wi-Fi control](dev/wifi.md).

It needs the phone and this computer on the same network, and it is for real phones: an emulator is reached through this computer's adb already, and `wifi on` says so.

## Turn it on

1. Plug the phone in by USB and allow USB debugging on it, so that `iphone-control devices` lists it as usable. The phone must be on a Wi-Fi network.
2. Run:

   ```bash
   iphone-control wifi on            # see below for which phone
   iphone-control wifi on <device>   # name it by its ID or name when there are several
   ```

   Without a device, it is the phone the instance is pinned to or the one selected (`iphone-control select`); else the one being controlled; else the only one on USB. Otherwise it asks you to name the device.

3. When it says `Enabled Wi-Fi control for <phone>, at 192.0.2.10:5555. You can unplug the cable.`, unplug.

What it does: reads the phone's Wi-Fi address over USB, asks the phone's adb to listen on port 5555 (`adb tcpip`; skipped when it already does), connects to `<address>:5555`, checks that the device answering there is the same phone, and only then remembers the address. If any step fails, nothing is remembered; and if this run opened port 5555, it closes it again, or the error says that the port stays open until `iphone-control wifi off` or the phone's next reboot.

If the phone's adb restarts on port 5555 but the request to do so reports an error, `wifi on` reads the phone's port once it is back on USB: on 5555 it carries on (and closes the port again if a later step fails); if the port can't be read, the error says that port 5555 may stay open until `iphone-control wifi off` or the phone's next reboot.

`wifi on` is refused while an AI task is running, because the agent on the phone restarts when Wi-Fi is turned on. Turn Wi-Fi on before the task starts, or while it is paused or taken over. A session that uses the tools directly (MCP, the CLI) can run it at any time. An AI task can never turn Wi-Fi control on or off itself: its own token is refused, since that is yours to do on the host.

```bash
iphone-control wifi list          # each phone, its address and whether it is connected
```

A line looks like `0A1B2C3D4E5F · 192.0.2.10:5555 · connected over Wi-Fi`; the last part is `not reachable` or `held by the instance <name>` when that is the case. With nothing turned on it says `Wi-Fi control is off for all devices`.

## Unplugging and plugging back

- **Unplug:** the agent on the phone keeps running and nothing restarts. A tool that is running does not fail, and no tap, swipe or typing is ever sent twice because of it.
- **Plug back in:** nothing restarts either. With the cable in, screenshots, the screen tree and the live picture go over USB because it is faster; every action (tap, swipe, typing, keys, opening apps) goes over the connection the agent runs on.
- **A read cut by the unplug** is tried once more over the agent's connection. Actions are never retried.
- **Wi-Fi drops while the cable is in:** the agent restarts over USB (a few seconds, no action is sent again). It does not move back to Wi-Fi by itself; that happens the next time it restarts or you run `wifi on` again.
- **The daemon restarts or Wi-Fi blinks:** the daemon reconnects to the remembered address by itself, at most every 60 s while it can't (waiting 10, 20, 40, then 60 s between tries).
- **The agent's connection ends:** when the agent was working (a check passed since it started), it starts again at once. An agent whose connection ends before any check passes is started again at once the first time, then after 60 s, 120 s and so on, and the third time in a row sends the agent-down alert.

`iphone-control status` shows which route the phone is on now.

## Several phones, one instance each

Give each phone its own instance (`iphone-control instance add <name> --platform android --device <device-id>`, which pins the instance to that phone) and run `wifi on` for each phone once with its cable in. Each instance only reconnects, switches and changes Wi-Fi control for the phone it is pinned to, and never takes a phone another instance holds. A phone that answers at an address remembered for another phone is dropped and left alone, so one phone is never shown another's permission dialog over and over. The address isn't tried again until the phone it was remembered for is plugged in and Wi-Fi is turned back on for it (or you run `wifi on` for it): being on the cable alone doesn't, since a phone off Wi-Fi then would send the daemon back to the other phone.

If the phone you control over Wi-Fi drops, an instance that is not pinned waits `ICTL_WIFI_HANDOFF_SECS` seconds (default 30) before it switches to another device, so a short blink does not change your phone in the middle of a task. A pinned instance never switches.

## After a reboot or a change of network

`adb tcpip` is gone when the phone restarts, and the remembered address is wrong when it joins another network. Nothing can reach it over Wi-Fi then, so plug it in by USB once. The daemon notices, turns Wi-Fi control on again (updating the address when it changed), and starts the agent over Wi-Fi. It does this once per plug-in, before the agent starts, so the agent isn't killed by the restart of the phone's adb; unplugging for more than 15 s counts as a new plug-in. If the phone isn't on Wi-Fi at that moment nothing changes, and it looks again about once a minute, but only while no AI task is open.

When the phone you control goes offline and Wi-Fi control is on for it, the alert (Telegram, Bark or Slack) says so and adds: if the phone restarted or changed networks, its Wi-Fi connection (adb tcpip) is gone: plug it in by USB once and the daemon turns Wi-Fi back on. Turning it back on sends no alert, since you are standing there with the cable.

## Turn it off

```bash
iphone-control wifi off              # see below for which phone
iphone-control wifi off <device-id>  # name an offline phone by its device ID
```

Without a device, it is the phone the instance is pinned to or the one selected; else the one being controlled; else the only phone Wi-Fi control is on for; else the only one on USB.

It forgets the phone, closes port 5555 on the phone (it switches adb back to USB, which restarts the phone's adb; the agent starts again over USB if the cable is in) and disconnects the address. If the phone was controlled over Wi-Fi alone, it is let go of at once and shows offline, with no offline alert; plug it in to control it again. A phone that can't be reached is forgotten on this computer all the same, and the reply says that port 5555 on the phone closes at its next reboot. `wifi off` also works while an AI task is running.

## Security

`adb tcpip` opens port 5555 on your LAN. Traffic is not encrypted; a computer still needs the RSA key you allowed on the phone, but anyone on the network can try to connect. Use it on a network you trust, and turn it off with `iphone-control wifi off` when you are done. `wifi on` says this every time it succeeds.

## A phone connected by hand

Only connections that `wifi on` made are used. If you ran `adb connect <ip>:5555` yourself, or left a phone in tcpip mode, the daemon ignores that connection, and `iphone-control devices` ends with `Ignored network connections not turned on with wifi on: <address>`, followed by what to do. Plug the phone in and run `iphone-control wifi on` once. Connections paired with Android's Wireless debugging (Android 11+) are used as before, and so are connections to this computer itself (`127.0.0.1`, `[::1]`, `localhost`: Windows Subsystem for Android, Genymotion, redroid), which no cable can turn on.

## Limits

- The port is always 5555.
- Wireless debugging with pairing (no cable at all, found again after an IP change) isn't supported by `wifi on`; it is planned for later.
- The CI emulator can't test it: its network address can't be reached from the host. It is tested with a fake adb and on a real phone.
