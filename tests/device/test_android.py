"""`--platform android` of the device scripts, offline: reading the Android daemon's answers, the platform's apps,
compare.py's spec targets and fetch_agent_apks.py. No MCP package, phone or network needed.

    python3 -m unittest discover -s tests/device -p 'test_*.py'
"""

import argparse
import asyncio
import contextlib
import hashlib
import io
import json
import re
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import compare
import device as dev

ROOT = Path(__file__).resolve().parents[2]
EMULATOR = "emulator:ictl-ci"
SERIAL = "0A1B2C3D4E5F"
# iphone_status of the Android daemon (crates/ictl-android-daemon/src/tools/mod.rs)
ANDROID_STATUS = (
    "Daemon: Ready\nAgent ready: True\nLocked: unlocked\nForeground app: com.google.android.apps.nexuslauncher\n"
    "Screen: 411.42857142857144x923.4285714285714 points\nPlatform: Android 16 · Google"
)
# Settings' own page on the emulator (list_elements)
SETTINGS_HOME = (
    'StaticText "Search Settings" id="search_bar_title" @(146,98) 148x27\n'
    'ScrollView "main_content_scrollable_container" @(206,525) 411x749\n'
    'StaticText "Apps" id="title" @(103,448) 46x27'
)


class AndroidTests(unittest.TestCase):
    def test_android_device_line_parses(self):
        # crates/ictl-android-daemon/src/devices.rs device_label, in both languages
        for line in (
            f"→ controlled ictl-ci (sdk_gphone64_arm64 Android 16, {EMULATOR})",
            f"→ 正在控制 ictl-ci(sdk_gphone64_arm64 Android 16,{EMULATOR})",
        ):
            text = f"1 connected, IPHONE_UDID pins {EMULATOR}:\n{line}\nauto-unlock not available on Android yet"
            with self.subTest(line=line):
                self.assertEqual(dev.controlled(text), ("sdk_gphone64_arm64", "16", EMULATOR))

    def test_android_serial_line_parses(self):
        text = (
            f"  ictl-ci (sdk_gphone64_arm64 Android 16, {EMULATOR})\n"
            f"→ controlled Pixel 8a (Pixel 8a Android 16, {SERIAL})"
        )
        self.assertEqual(dev.controlled(text), ("Pixel 8a", "16", SERIAL))
        # the only device, no arrow
        self.assertEqual(dev.controlled(f"Pixel 8a (Pixel 8a Android 15, {SERIAL})"), ("Pixel 8a", "15", SERIAL))

    def test_platform_flag_beats_env(self):
        self.assertEqual(dev.platform_from("ios", {"ICTL_PLATFORM": "android"}).name, "ios")
        self.assertEqual(dev.platform_from("android", {}).name, "android")
        self.assertEqual(dev.platform_from(None, {"ICTL_PLATFORM": "android"}).name, "android")
        # as `iphone-control daemon` reads it: unset or empty is iOS
        self.assertEqual(dev.platform_from(None, {}).name, "ios")
        self.assertEqual(dev.platform_from(None, {"ICTL_PLATFORM": ""}).name, "ios")
        with self.assertRaises(ValueError):
            dev.platform_from(None, {"ICTL_PLATFORM": "windows"})
        # the scripts' `--platform` flag
        ap = argparse.ArgumentParser()
        dev.platform_arg(ap)
        self.assertEqual(ap.parse_args(["--platform", "android"]).platform, "android")
        self.assertIsNone(ap.parse_args([]).platform)
        with contextlib.redirect_stderr(io.StringIO()), self.assertRaises(SystemExit):
            ap.parse_args(["--platform", "windows"])

    def test_android_line_says_android_and_agent(self):
        d = dev.Device(platform="android")
        d.model, d.ios, d.udid = dev.controlled(f"→ controlled ictl-ci (sdk_gphone64_arm64 Android 16, {EMULATOR})")
        dev.read_status(d, ANDROID_STATUS)
        self.assertEqual(d.line(), f"sdk_gphone64_arm64, Android 16, 411.429x923.429 pt, agent, {EMULATOR}")
        self.assertTrue(dev.ready(ANDROID_STATUS, dev.PLATFORMS["android"].unavailable))

    def test_android_unavailable_matches_the_agent_text(self):
        unavailable = dev.PLATFORMS["android"].unavailable
        core = (ROOT / "crates/ictl-android-daemon/src/core.rs").read_text(encoding="utf-8")
        body = core[core.index("pub(crate) fn describe_state"):]
        body = body[: body.index("\n}\n")]
        texts = re.findall(r'"([^"]*UiAutomator2[^"]*)"', body)
        self.assertEqual(len(texts), 4, texts)  # starting and failed to start, in both languages
        for text in texts:
            with self.subTest(text=text):
                self.assertTrue(any(u in text for u in unavailable))
                self.assertFalse(dev.ready(f"Daemon: {text}\nScreen: 411x923 points", unavailable))
        # an answer from a working agent doesn't mention it
        self.assertFalse(any(u in ANDROID_STATUS for u in unavailable))

    def test_ios_constants_are_unchanged(self):
        self.assertEqual(
            (dev.CLOCK, dev.SETTINGS, dev.SAFARI, dev.SPRINGBOARD),
            ("com.apple.mobiletimer", "com.apple.Preferences", "com.apple.mobilesafari", "com.apple.springboard"),
        )
        self.assertEqual(dev.UNAVAILABLE, ["WDA 不可用", "WDA unavailable"])
        ios = dev.PLATFORMS["ios"]
        self.assertEqual(
            (ios.name, ios.clock, ios.settings, ios.browser, ios.home, ios.search_kind, ios.unavailable),
            ("ios", dev.CLOCK, dev.SETTINGS, dev.SAFARI, (dev.SPRINGBOARD,), "SearchField", tuple(dev.UNAVAILABLE)),
        )
        android = dev.PLATFORMS["android"]
        self.assertEqual(
            (android.clock, android.settings, android.browser, android.home, android.search_kind),
            ("com.google.android.deskclock", "com.android.settings", "com.android.chrome",
             ("com.google.android.apps.nexuslauncher", "com.android.launcher3"), "TextField"),
        )
        self.assertIs(dev.platform_from(None, {}), ios)
        # an iPhone's line and reading as before
        udid = "00008020-1111111111111111"
        d = dev.Device(model="iPhone16,2", ios="27.2.1", udid=udid, w=393, h=852, native=True)
        self.assertEqual(d.line(), f"iPhone16,2, iOS 27.2.1, 393x852 pt, native, {udid}")
        d.native = False
        self.assertEqual(d.line(), f"iPhone16,2, iOS 27.2.1, 393x852 pt, WDA, {udid}")
        self.assertEqual(dev.controlled(f"→ Phone (iPhone16,2 iOS 27.2.1, {udid})"), ("iPhone16,2", "27.2.1", udid))
        self.assertTrue(dev.ready("Screen: 393x852 points"))
        self.assertFalse(dev.ready("WDA unavailable\nScreen: 393x852 points"))
        # on iOS a tab bar is Buttons only, as before: a selected StaticText is no tab
        row = 'Button "A" @(40,54) 60x36\nStaticText "B" value="1" @(110,54) 60x36\nButton "C" @(180,54) 60x36\nButton "D" @(250,54) 60x36'
        self.assertEqual(dev.tabs(row), [])

    def test_android_clock_tabs_and_selection(self):
        # list_elements of Clock on the emulator: the selected tab can't be tapped, so it is a StaticText
        text = (
            'Button "Alarms" id="tab_menu_alarm" @(41,867) 82x64\n'
            'Button "World Clock" id="tab_menu_clock" @(123,867) 82x64\n'
            'StaticText "Timers" id="tab_menu_timer" value="1" @(206,867) 82x64\n'
            'StaticText "Timers" id="navigation_bar_item_large_label_view" value="1" @(205,885) 43x15\n'
            'Button "Stopwatch" id="tab_menu_stopwatch" @(288,867) 82x64\n'
            'Button "Bedtime" id="tab_menu_bedtime" @(370,867) 82x64'
        )
        tabs = dev.clock_tabs(text, dev.PLATFORMS["android"])
        self.assertEqual([t.label for t in tabs], ["Alarms", "World Clock", "Timers", "Stopwatch", "Bedtime"])
        self.assertEqual([t.label for t in tabs if t.value == "1"], ["Timers"])
        self.assertEqual(dev.clock_tabs(text, dev.PLATFORMS["ios"]), [])
        self.assertTrue(dev.is_selected(text, "Timers"))
        self.assertFalse(dev.is_selected(text, "Alarms"))
        self.assertEqual(dev.elements(text)[0].name, "tab_menu_alarm")

    def test_front_app_is_read_in_both_languages(self):
        self.assertEqual(dev.front_app(ANDROID_STATUS), "com.google.android.apps.nexuslauncher")
        self.assertEqual(dev.front_app("守护进程: 就绪\n前台 App: com.android.settings\n屏幕: 1x1 点"), "com.android.settings")
        self.assertEqual(dev.front_app("Daemon: Starting the UiAutomator2 agent"), "")

    FIELD_CAME = 'Appeared: TextField "Search settings" id="open_search_view_edit_text" @(156,56) 216x48 (0.4 s)'
    NO_FIELD = 'No element matching kind=TextField appeared within 10 s; take a screenshot to look at the screen'

    def run_search(self, front: str, launch_error: bool = False, listed: str = SETTINGS_HOME, waits=None):
        """open_settings_search against a fake MCP client: the calls it made, and what it returned. `waits`: what
        each iphone_wait_for answers, in turn (the field comes at once if left out)"""
        calls = []
        waits = list(waits if waits is not None else [(False, self.FIELD_CAME)])

        async def call(name, args):
            calls.append((name, args))
            if name == "iphone_launch_app":
                return launch_error, "Launched com.android.settings"
            if name == "iphone_status":
                return False, ANDROID_STATUS.replace("com.google.android.apps.nexuslauncher", front)
            if name == "iphone_list_elements":
                return False, listed
            if name == "iphone_wait_for":
                return waits.pop(0)
            return False, "ok"

        why = asyncio.run(dev.open_settings_search(call, dev.PLATFORMS["android"]))
        return [n for n, _ in calls], calls, why

    def test_settings_search_is_tapped_only_with_settings_in_front(self):
        # Settings, or its search page (another package on Google's images): the search element is tapped
        for front in ("com.android.settings", "com.google.android.settings.intelligence"):
            names, calls, why = self.run_search(front)
            self.assertIsNone(why, front)
            self.assertEqual(
                names, ["iphone_launch_app", "iphone_status", "iphone_list_elements", "iphone_tap", "iphone_wait_for"]
            )
            self.assertEqual(calls[3][1], {"x": 146.0, "y": 98.0, "then": "elements"})
            self.assertEqual(calls[4][1], {"text": "", "kind": "TextField", "timeout": dev.SEARCH_FIELD_WAIT})
        # the launcher in front (its own search bar says "search" too): no tap, no typing, Home
        launcher_search = 'Button "Google search" id="search_container_hotseat" @(206,850) 343x63'
        names, _, why = self.run_search("com.google.android.apps.nexuslauncher", listed=launcher_search)
        self.assertIn("isn't in front", why)
        self.assertIn("com.google.android.apps.nexuslauncher", why)
        self.assertEqual(names, ["iphone_launch_app", "iphone_status", "iphone_press_button"])
        # launching failed: nothing else but Home
        names, _, why = self.run_search("com.android.settings", launch_error=True)
        self.assertEqual(names, ["iphone_launch_app", "iphone_press_button"])
        self.assertIn("launching Settings failed", why)
        # Settings in front without a search element: no tap
        names, _, why = self.run_search("com.android.settings", listed='StaticText "Apps" id="title" @(103,448) 46x27')
        self.assertEqual(names, ["iphone_launch_app", "iphone_status", "iphone_list_elements", "iphone_press_button"])
        self.assertIsNotNone(why)
        for name in names:
            self.assertNotIn(name, ("iphone_tap", "iphone_type_text"))

    def test_settings_search_waits_for_its_field_and_taps_once_more(self):
        # CI's emulator: the search page comes late, or the first tap lands while Settings is still coming up. Nobody
        # types before the field is there: the search is tapped once more, then it is given up with Home
        tapped = ["iphone_list_elements", "iphone_tap", "iphone_wait_for"]
        names, _, why = self.run_search("com.android.settings", waits=[(True, self.NO_FIELD), (False, self.FIELD_CAME)])
        self.assertIsNone(why)
        self.assertEqual(names, ["iphone_launch_app", "iphone_status"] + tapped * 2)
        names, _, why = self.run_search("com.android.settings", waits=[(True, self.NO_FIELD), (True, self.NO_FIELD)])
        self.assertEqual(names, ["iphone_launch_app", "iphone_status"] + tapped * 2 + ["iphone_press_button"])
        self.assertIn("no search field came", why)
        self.assertNotIn("iphone_type_text", names)

    def test_compare_targets_flag_over_and_ok(self):
        def step(tool, args, seconds):
            return {"tool": tool, "args": args, "seconds": seconds, "unlock_seconds": 0, "ok": True}

        run = [
            step("iphone_tap_element", {"text": "Alarms", "then": "elements"}, 1.2),
            step("iphone_screenshot", {}, 0.9),
            step("iphone_list_elements", {"limit": 40}, 0.5),
            step("iphone_press_button", {"button": "home"}, 3.0),  # no target
        ]
        with tempfile.TemporaryDirectory() as folder:
            path = Path(folder) / "android.json"
            path.write_text(json.dumps({"device": "fixture", "runs": [run, run]}))
            for extra, code in (([], 0), (["--strict"], 1)):
                out = io.StringIO()
                with patch.object(sys, "argv", ["compare.py", "--targets", "android", *extra, str(path)]), \
                        contextlib.redirect_stdout(out):
                    self.assertEqual(compare.main(), code, extra)
                lines = out.getvalue().splitlines()
                tap = next(ln for ln in lines if "iphone_tap_element" in ln)
                shot = next(ln for ln in lines if "iphone_screenshot" in ln)
                listed = next(ln for ln in lines if "iphone_list_elements" in ln)
                self.assertTrue(tap.rstrip().endswith("OK") and "1.5" in tap, tap)
                self.assertTrue(shot.rstrip().endswith("OVER") and "0.8" in shot, shot)
                self.assertTrue(listed.rstrip().endswith("OK") and "1.0" in listed, listed)
                self.assertFalse(any("iphone_press_button" in ln for ln in lines), lines)
            # all within the targets: --strict passes too
            fast = [step("iphone_screenshot", {}, 0.3)]
            path.write_text(json.dumps({"device": "fixture", "runs": [fast]}))
            with patch.object(sys, "argv", ["compare.py", "--targets", "android", "--strict", str(path)]), \
                    contextlib.redirect_stdout(io.StringIO()):
                self.assertEqual(compare.main(), 0)

    def test_fetch_reads_version_and_hashes_from_agent_rs(self):
        import fetch_agent_apks as fetch
        agent = fetch.read_agent(ROOT / "crates/ictl-android/src/agent.rs")
        rs = (ROOT / "crates/ictl-android/src/agent.rs").read_text(encoding="utf-8")
        self.assertRegex(agent.version, r"^\d+\.\d+\.\d+$")
        self.assertIn(f'AGENT_VERSION: &str = "{agent.version}"', rs)
        self.assertIn(f'SERVER_APK_SHA256: &str = "{agent.server_sha256}"', rs)
        self.assertIn(f'TEST_APK_SHA256: &str = "{agent.test_sha256}"', rs)
        self.assertEqual(
            fetch.urls(agent),
            [
                (f"https://github.com/appium/appium-uiautomator2-server/releases/download/v{agent.version}/"
                 f"appium-uiautomator2-server-v{agent.version}.apk", agent.server_sha256),
                (f"https://github.com/appium/appium-uiautomator2-server/releases/download/v{agent.version}/"
                 "appium-uiautomator2-server-debug-androidTest.apk", agent.test_sha256),
            ],
        )

    def test_fetch_downloads_checks_and_refuses_a_wrong_hash(self):
        import fetch_agent_apks as fetch
        with tempfile.TemporaryDirectory() as folder:
            folder = Path(folder)
            release = folder / "release" / "v1.2.3"
            release.mkdir(parents=True)
            server, test = b"server apk", b"test apk"
            (release / "appium-uiautomator2-server-v1.2.3.apk").write_bytes(server)
            (release / "appium-uiautomator2-server-debug-androidTest.apk").write_bytes(test)
            sha = lambda b: hashlib.sha256(b).hexdigest()  # noqa: E731
            rs = folder / "agent.rs"
            rs.write_text(
                'pub const AGENT_VERSION: &str = "1.2.3";\n'
                f'pub const SERVER_APK_SHA256: &str = "{sha(server)}";\n'
                f'pub const TEST_APK_SHA256: &str = "{sha(test)}";\n'
            )
            base = (folder / "release").as_uri()
            dest = folder / "out"
            out = io.StringIO()
            with contextlib.redirect_stdout(out), contextlib.redirect_stderr(io.StringIO()):
                code = fetch.main(["--agent-rs", str(rs), "--base-url", base, str(dest)])
            self.assertEqual(code, 0)
            self.assertEqual((dest / "appium-uiautomator2-server-v1.2.3.apk").read_bytes(), server)
            self.assertIn(f"ICTL_U2_SERVER_APK={dest / 'appium-uiautomator2-server-v1.2.3.apk'}", out.getvalue())
            self.assertIn(f"ICTL_U2_TEST_APK={dest / 'appium-uiautomator2-server-debug-androidTest.apk'}", out.getvalue())

            # the release's file isn't the one agent.rs names: exit 1, nothing left behind
            (release / "appium-uiautomator2-server-debug-androidTest.apk").write_bytes(b"tampered")
            dest2 = folder / "out2"
            with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
                code = fetch.main(["--agent-rs", str(rs), "--base-url", base, str(dest2)])
            self.assertEqual(code, 1)
            self.assertFalse((dest2 / "appium-uiautomator2-server-debug-androidTest.apk").exists())

            # a file already there with the right hash is kept, a wrong one is replaced
            (release / "appium-uiautomator2-server-debug-androidTest.apk").write_bytes(test)
            (dest / "appium-uiautomator2-server-v1.2.3.apk").write_bytes(b"stale")
            err = io.StringIO()
            with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(err):
                self.assertEqual(fetch.main(["--agent-rs", str(rs), "--base-url", base, str(dest)]), 0)
            self.assertIn("have ", err.getvalue(), "the test APK was kept")
            self.assertEqual((dest / "appium-uiautomator2-server-v1.2.3.apk").read_bytes(), server)

            # a stale file with another hash is removed even when the download fails too
            (release / "appium-uiautomator2-server-debug-androidTest.apk").write_bytes(b"tampered")
            (dest / "appium-uiautomator2-server-debug-androidTest.apk").write_bytes(b"stale")
            with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
                self.assertEqual(fetch.main(["--agent-rs", str(rs), "--base-url", base, str(dest)]), 1)
            self.assertFalse((dest / "appium-uiautomator2-server-debug-androidTest.apk").exists())

            # only https: (and file:, for tests)
            for url in ("http://example.invalid/releases", "ftp://example.invalid/x"):
                err = io.StringIO()
                with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(err):
                    self.assertEqual(fetch.main(["--agent-rs", str(rs), "--base-url", url, str(folder / "out3")]), 1)
                self.assertIn("https:", err.getvalue())
                self.assertFalse((folder / "out3").exists())


if __name__ == "__main__":
    unittest.main()
