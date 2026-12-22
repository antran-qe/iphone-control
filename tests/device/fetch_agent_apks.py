"""Downloads the UiAutomator2 agent's two APKs that the Android daemon installs, and checks them.

    python3 tests/device/fetch_agent_apks.py DIR
    python3 tests/device/fetch_agent_apks.py DIR >> "$GITHUB_ENV"     # in CI: the two variables for the daemon

The version and both SHA-256 come from crates/ictl-android/src/agent.rs (`AGENT_VERSION`, `SERVER_APK_SHA256`,
`TEST_APK_SHA256`), so there is one place to change them. The files come from the `appium/appium-uiautomator2-server`
release of that version on GitHub. A file already in DIR with the right hash is kept. It prints
`ICTL_U2_SERVER_APK=<path>` and `ICTL_U2_TEST_APK=<path>`; progress goes to stderr. A download whose hash isn't the
one agent.rs names is deleted (so is a file already in DIR with another hash), and the exit code is 1. Only https:
(and file:, for tests) addresses are used. Standard library only.
"""

import argparse
import hashlib
import os
import re
import ssl
import sys
import tempfile
import urllib.request
from dataclasses import dataclass
from pathlib import Path

AGENT_RS = Path(__file__).resolve().parents[2] / "crates" / "ictl-android" / "src" / "agent.rs"
RELEASES = "https://github.com/appium/appium-uiautomator2-server/releases/download"
TEST_APK = "appium-uiautomator2-server-debug-androidTest.apk"


@dataclass(frozen=True)
class Agent:
    version: str
    server_sha256: str
    test_sha256: str


def read_agent(path: Path = AGENT_RS) -> Agent:
    """The agent's version and the two APKs' SHA-256, as agent.rs pins them"""
    text = Path(path).read_text(encoding="utf-8")

    def const(name: str, value: str) -> str:
        m = re.search(rf'\bconst {name}: &str = "({value})";', text)
        if not m:
            raise ValueError(f"{path}: no {name}")
        return m.group(1)

    return Agent(
        const("AGENT_VERSION", r"\d+\.\d+\.\d+"),
        const("SERVER_APK_SHA256", "[0-9a-fA-F]{64}").lower(),
        const("TEST_APK_SHA256", "[0-9a-fA-F]{64}").lower(),
    )


def urls(agent: Agent, base: str = RELEASES) -> list[tuple[str, str]]:
    """(URL, SHA-256) of the server APK, then of the test APK"""
    tag = f"{base.rstrip('/')}/v{agent.version}"
    return [
        (f"{tag}/appium-uiautomator2-server-v{agent.version}.apk", agent.server_sha256),
        (f"{tag}/{TEST_APK}", agent.test_sha256),
    ]


def sha256(path: Path) -> str:
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def _context() -> ssl.SSLContext:
    # python.org's builds for macOS come without CA certificates: the system's bundle then
    if not ssl.get_default_verify_paths().cafile and os.path.exists("/etc/ssl/cert.pem"):
        return ssl.create_default_context(cafile="/etc/ssl/cert.pem")
    return ssl.create_default_context()


def download(url: str, sha: str, dest: Path) -> Path:
    """`url` into `dest` (a directory) under its own name, unless a file with hash `sha` is there already. Raises
    ValueError, and leaves nothing behind, when the download's hash is another"""
    path = dest / url.rsplit("/", 1)[1]
    if path.exists():
        if sha256(path) == sha:
            print(f"have {path}", file=sys.stderr)
            return path
        # not the APK agent.rs names: never left where the daemon would be pointed at it
        path.unlink()
    print(f"get  {url}", file=sys.stderr)
    req = urllib.request.Request(url, headers={"User-Agent": "iphone-control-tests"})
    kw = {"context": _context()} if url.startswith("https:") else {}
    fd, tmp = tempfile.mkstemp(dir=dest, prefix=".part-")
    try:
        with os.fdopen(fd, "wb") as out, urllib.request.urlopen(req, timeout=300, **kw) as r:
            while chunk := r.read(1 << 20):
                out.write(chunk)
        got = sha256(Path(tmp))
        if got != sha:
            raise ValueError(f"{url}: SHA-256 is {got}, agent.rs says {sha}")
        os.replace(tmp, path)
    finally:
        if os.path.exists(tmp):
            os.remove(tmp)
    return path


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("dest", type=Path, help="directory for the two APKs (created if missing)")
    ap.add_argument("--agent-rs", type=Path, default=AGENT_RS, help="where the version and hashes are read")
    ap.add_argument("--base-url", default=RELEASES, help="the releases' download address (tests: a file:// URL)")
    a = ap.parse_args(argv)
    if not a.base_url.startswith(("https:", "file:")):
        print(f"fetch_agent_apks: --base-url must be https: (or file: in tests), not {a.base_url}", file=sys.stderr)
        return 1
    try:
        agent = read_agent(a.agent_rs)
        a.dest.mkdir(parents=True, exist_ok=True)
        server, test = (download(url, sha, a.dest) for url, sha in urls(agent, a.base_url))
    except (OSError, ValueError) as e:
        print(f"fetch_agent_apks: {e}", file=sys.stderr)
        return 1
    print(f"ICTL_U2_SERVER_APK={server.absolute()}")
    print(f"ICTL_U2_TEST_APK={test.absolute()}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
