"""Fetches the Android agent's official APKs for a release (Python 3 standard library only).

    python3 packaging/android_agent.py fetch DEST

Writes DEST/uiautomator2-server.apk, DEST/uiautomator2-server-test.apk and DEST/uiautomator2-server-LICENSE (and
DEST/uiautomator2-server-NOTICE when packaging/licenses has one): the flat names the release archive, the .deb and the
Homebrew formula use. The APKs are the official, unmodified appium-uiautomator2-server release files, not re-signed. The
version and both SHA-256 are read from crates/ictl-android/src/agent.rs, so there is one place to change them. A download
that fails or whose hash differs makes the exit code 1 and leaves no file of the three (or four) in DEST.
"""
import argparse
import hashlib
import os
from pathlib import Path
import re
import shutil
import ssl
import sys
import urllib.parse
import urllib.request
from dataclasses import dataclass

ROOT = Path(__file__).resolve().parents[1]
AGENT_RS = ROOT / "crates/ictl-android/src/agent.rs"
LICENSES = ROOT / "packaging/licenses"
RELEASES = "https://github.com/appium/appium-uiautomator2-server/releases/download"
TEST_APK = "appium-uiautomator2-server-debug-androidTest.apk"
LIMIT = 64 * 1024 * 1024
SERVER_NAME, TEST_NAME = "uiautomator2-server.apk", "uiautomator2-server-test.apk"
LICENSE_NAME, NOTICE_NAME = "uiautomator2-server-LICENSE", "uiautomator2-server-NOTICE"


@dataclass(frozen=True)
class Agent:
    version: str
    server_sha256: str
    test_sha256: str


def read_agent(path=AGENT_RS):
    """The agent's version and the two APKs' SHA-256, as agent.rs pins them."""
    text = Path(path).read_text(encoding="utf-8")

    def const(name, value):
        found = re.search(rf'\bconst {name}: &str = "({value})";', text)
        if not found:
            raise ValueError(f"{path}: no {name}")
        return found.group(1)

    return Agent(const("AGENT_VERSION", r"\d+\.\d+\.\d+"),
                 const("SERVER_APK_SHA256", "[0-9a-fA-F]{64}").lower(),
                 const("TEST_APK_SHA256", "[0-9a-fA-F]{64}").lower())


def urls(agent):
    """(URL, SHA-256) of the server APK, then of the test APK."""
    tag = f"{RELEASES}/v{agent.version}"
    return [(f"{tag}/appium-uiautomator2-server-v{agent.version}.apk", agent.server_sha256),
            (f"{tag}/{TEST_APK}", agent.test_sha256)]


def require_https(url):
    if urllib.parse.urlparse(url).scheme != "https":
        raise ValueError(f"only https addresses are fetched, not {url}")


class HttpsOnlyRedirects(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        require_https(newurl)
        return super().redirect_request(req, fp, code, msg, headers, newurl)


def context():
    # python.org's builds for macOS come without CA certificates: use the system's bundle then
    if not ssl.get_default_verify_paths().cafile and os.path.exists("/etc/ssl/cert.pem"):
        return ssl.create_default_context(cafile="/etc/ssl/cert.pem")
    return ssl.create_default_context()


def download(url, path):
    """`url` into the new file `path`; the caller checks the hash."""
    require_https(url)
    opener = urllib.request.build_opener(HttpsOnlyRedirects(), urllib.request.HTTPSHandler(context=context()))
    request = urllib.request.Request(url, headers={"User-Agent": "iphone-control-packaging"})
    print(f"get {url}", file=sys.stderr)
    count = 0
    with opener.open(request, timeout=300) as response, path.open("xb") as out:
        while chunk := response.read(1 << 20):
            count += len(chunk)
            if count > LIMIT:
                raise ValueError(f"{url} is larger than {LIMIT} bytes")
            out.write(chunk)


def sha256(path):
    result = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            result.update(chunk)
    return result.hexdigest()


def fetch(dest, agent=None):
    """Download both APKs into `dest` and add the licence file(s). Nothing is renamed into place until both hashes are
    right, so a failure leaves none of the files behind."""
    agent = agent or read_agent()
    dest = Path(dest)
    dest.mkdir(parents=True, exist_ok=True)
    notice = LICENSES / "appium-uiautomator2-server-NOTICE"
    sources = [(LICENSES / "appium-uiautomator2-server-LICENSE", LICENSE_NAME)]
    sources += [(notice, NOTICE_NAME)] if notice.is_file() else []
    parts = []
    try:
        for (url, expected), name in zip(urls(agent), (SERVER_NAME, TEST_NAME)):
            part = dest / (name + ".part")
            part.unlink(missing_ok=True)
            parts.append((part, dest / name))
            download(url, part)
            actual = sha256(part)
            if actual != expected:
                raise ValueError(f"{url}: SHA-256 is {actual}, agent.rs says {expected}")
        for source, name in sources:
            part = dest / (name + ".part")
            part.unlink(missing_ok=True)
            parts.append((part, dest / name))
            shutil.copyfile(source, part)
        for part, final in parts:
            os.replace(part, final)
    finally:
        for part, _ in parts:
            part.unlink(missing_ok=True)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    parser.add_argument("command", choices=["fetch"])
    parser.add_argument("dest", type=Path)
    args = parser.parse_args(argv)
    try:
        fetch(args.dest, read_agent())
    except (OSError, ValueError) as err:
        print(f"android_agent: {err}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
