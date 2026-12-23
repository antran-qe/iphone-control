"""packaging/android_agent.py: the agent's official APKs, pinned in agent.rs, fetched without network in these tests."""
import hashlib
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import android_agent

ROOT = Path(__file__).resolve().parents[1]
SERVER, TEST = b"server apk bytes", b"test apk bytes"


def sha(data):
    return hashlib.sha256(data).hexdigest()


class AndroidAgentTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.dest = Path(tmp.name) / "agent"
        self.agent = android_agent.Agent("10.6.6", sha(SERVER), sha(TEST))
        self.served = {}
        self.fetched = []

        def download(url, path):
            self.fetched.append(url)
            path.write_bytes(self.served[url])

        patcher = patch.object(android_agent, "download", download)
        patcher.start()
        self.addCleanup(patcher.stop)
        (server_url, _), (test_url, _) = android_agent.urls(self.agent)
        self.served = {server_url: SERVER, test_url: TEST}

    def test_reads_version_and_hashes_from_agent_rs(self):
        agent = android_agent.read_agent(ROOT / "crates/ictl-android/src/agent.rs")
        self.assertEqual(agent.version, "10.6.6")
        self.assertEqual(agent.server_sha256, "8ff760a2a86b487f53090fbdcd5b0360e67d02bb811887d527a9557b0d59c80d")
        self.assertEqual(agent.test_sha256, "e6f729287d72351388fd66597c35b69988b9091a7011954bf92a55d416cb1e1c")

    def test_fetch_writes_flat_names(self):
        android_agent.fetch(self.dest, self.agent)
        names = {p.name for p in self.dest.iterdir()}
        self.assertEqual(names, {"uiautomator2-server.apk", "uiautomator2-server-test.apk", "uiautomator2-server-LICENSE"})
        self.assertEqual((self.dest / "uiautomator2-server.apk").read_bytes(), SERVER)
        self.assertEqual((self.dest / "uiautomator2-server-test.apk").read_bytes(), TEST)
        license_text = (self.dest / "uiautomator2-server-LICENSE").read_text()
        self.assertIn("Apache License", license_text)
        self.assertEqual(license_text, (ROOT / "packaging/licenses/appium-uiautomator2-server-LICENSE").read_text())

    def test_notice_is_shipped_when_the_repo_has_one(self):
        with tempfile.TemporaryDirectory() as licenses:
            licenses = Path(licenses)
            (licenses / "appium-uiautomator2-server-LICENSE").write_text("license")
            (licenses / "appium-uiautomator2-server-NOTICE").write_text("notice")
            with patch.object(android_agent, "LICENSES", licenses):
                android_agent.fetch(self.dest, self.agent)
        self.assertEqual((self.dest / "uiautomator2-server-NOTICE").read_text(), "notice")

    def test_wrong_hash_fails_and_writes_nothing(self):
        for bad in (0, 1):
            with self.subTest(bad=bad):
                (server_url, _), (test_url, _) = android_agent.urls(self.agent)
                self.served = {server_url: b"tampered" if bad == 0 else SERVER, test_url: b"tampered" if bad else TEST}
                with self.assertRaisesRegex(ValueError, "SHA-256"):
                    android_agent.fetch(self.dest, self.agent)
                self.assertEqual(list(self.dest.iterdir()) if self.dest.exists() else [], [])

    def test_download_failure_writes_nothing(self):
        def broken(url, path):
            path.write_bytes(b"half")
            raise OSError("connection reset")

        with patch.object(android_agent, "download", broken), self.assertRaises(OSError):
            android_agent.fetch(self.dest, self.agent)
        self.assertEqual(list(self.dest.iterdir()) if self.dest.exists() else [], [])

    def test_main_exits_nonzero_on_a_wrong_hash(self):
        (server_url, _), _ = android_agent.urls(self.agent)
        self.served[server_url] = b"tampered"
        with patch.object(android_agent, "read_agent", return_value=self.agent):
            self.assertEqual(android_agent.main(["fetch", str(self.dest)]), 1)
            self.assertEqual(list(self.dest.iterdir()) if self.dest.exists() else [], [])
            self.served[server_url] = SERVER
            self.assertEqual(android_agent.main(["fetch", str(self.dest)]), 0)

    def test_urls_are_the_official_release(self):
        agent = android_agent.read_agent(ROOT / "crates/ictl-android/src/agent.rs")
        base = "https://github.com/appium/appium-uiautomator2-server/releases/download/v10.6.6/"
        self.assertEqual(android_agent.urls(agent), [
            (base + "appium-uiautomator2-server-v10.6.6.apk", agent.server_sha256),
            (base + "appium-uiautomator2-server-debug-androidTest.apk", agent.test_sha256),
        ])

    def test_only_https_is_fetched(self):
        with self.assertRaisesRegex(ValueError, "https"):
            android_agent.require_https("http://github.com/appium/appium-uiautomator2-server/x.apk")
        with self.assertRaisesRegex(ValueError, "https"):
            android_agent.require_https("file:///etc/passwd")


if __name__ == "__main__":
    unittest.main()
