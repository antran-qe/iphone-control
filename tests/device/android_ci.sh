#!/usr/bin/env bash
# Runs the Android device scenarios on an emulator: the CI job `android-emulator` (.github/workflows/ci.yml) runs
# this inside reactivecircus/android-emulator-runner, and it works on any emulator you have started yourself.
#
#     bash tests/device/android_ci.sh        # from the repository root (it changes there by itself)
#
# What it does: fetches the UiAutomator2 agent's two APKs (fetch_agent_apks.py, hashes checked), builds
# target/debug/iphone-control when it isn't there, starts the Android daemon on a socket and a data directory of its
# own, waits up to 180 s for `status` to say it is ready, then runs `scenarios.py --platform android` and
# `tasks.py --platform android` and keeps their output and the screenshots in $ARTIFACT_DIR. A trap stops the daemon
# it started, by its PID, and nothing else.
#
# Environment (all optional):
#   ICTL_CI_AVD       the AVD's name; the daemon is pinned to `emulator:<name>` (default ictl-ci, as in CI)
#   ICTL_CI_APK_DIR   where the agent's APKs are kept (default $RUNNER_TEMP/ictl-agent-apks, else a temporary one)
#   ARTIFACT_DIR      logs and shots/ (default ./android-artifacts)
#   ICTL_CI_BIN       the iphone-control binary (default target/debug/iphone-control)
#   ICTL_CI_PYTHON    the Python with tests/device/requirements.txt installed (default .venv/bin/python, else python3)
#   ICTL_CI_LOCK=1    also run the `lock` scenario. Off by default: it locks the screen, and an emulator with a PIN
#                     stays locked until somebody types it. The CI emulator has no PIN
# The emulator must be the only device adb lists (the daemon is pinned to the AVD, but a second device is a risk
# not worth taking). It is left on the home screen.

set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/../.."
ROOT=$PWD

AVD=${ICTL_CI_AVD:-ictl-ci}
ARTIFACT_DIR=${ARTIFACT_DIR:-$ROOT/android-artifacts}
BIN=${ICTL_CI_BIN:-$ROOT/target/debug/iphone-control}
TMP_BASE=${RUNNER_TEMP:-${TMPDIR:-/tmp}}
APK_DIR=${ICTL_CI_APK_DIR:-$TMP_BASE/ictl-agent-apks}
READY_SECS=180
# the apps the scenarios use (tests/device/device.py PLATFORMS["android"]). Clock and Settings are needed by every
# scenario; Chrome only by `scope` and the link cases; the home tuple is the launcher
NEEDED_APPS=(com.google.android.deskclock com.android.settings)
OPTIONAL_APPS=(com.android.chrome com.google.android.apps.nexuslauncher com.android.launcher3)

if [ -n "${ICTL_CI_PYTHON:-}" ]; then
  PY=$ICTL_CI_PYTHON
elif [ -x "$ROOT/.venv/bin/python" ]; then
  PY=$ROOT/.venv/bin/python
else
  PY=python3
fi

say() { printf '== %s\n' "$*"; }
die() { printf 'android_ci: %s\n' "$*" >&2; exit 1; }

if ! command -v adb >/dev/null 2>&1; then
  for d in "${ANDROID_HOME:-}" "${ANDROID_SDK_ROOT:-}"; do
    if [ -n "$d" ] && [ -x "$d/platform-tools/adb" ]; then PATH=$d/platform-tools:$PATH; break; fi
  done
fi
command -v adb >/dev/null 2>&1 || die "adb is not on PATH (and ANDROID_HOME has no platform-tools)"

mkdir -p "$ARTIFACT_DIR/shots" "$APK_DIR"
WORK=$(mktemp -d "$TMP_BASE/ictl-android-ci.XXXXXX")
SOCKET=$WORK/ctl.sock
DATA=$WORK/data
# settings of its own: the daemon and the CLI must not read the developer's own (which may name an iPhone)
export XDG_CONFIG_HOME=$WORK/config
# the scripts and the CLI read the English texts
export IPHONE_CONTROL_LANG=en
mkdir -p "$DATA" "$XDG_CONFIG_HOME"

DAEMON_PID=
# shellcheck disable=SC2329  # run by the EXIT trap
stop_daemon() {
  if [ -n "$DAEMON_PID" ] && kill -0 "$DAEMON_PID" 2>/dev/null; then
    kill "$DAEMON_PID" 2>/dev/null || true
    # it stops by itself within a few seconds; give it ten before the hard stop
    for _ in $(seq 20); do kill -0 "$DAEMON_PID" 2>/dev/null || break; sleep 0.5; done
    kill -9 "$DAEMON_PID" 2>/dev/null || true
    wait "$DAEMON_PID" 2>/dev/null || true
  fi
  DAEMON_PID=
}
trap stop_daemon EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

# ---- the emulator
say "adb devices"
adb devices | tee "$ARTIFACT_DIR/adb-devices.txt"
# a bounded wait (about 300 s; macOS has no `timeout`)
n=0
for _ in $(seq 150); do
  n=$(adb devices | awk 'NR > 1 && $2 == "device"' | wc -l | tr -d ' ')
  [ "$n" -ge 1 ] && break
  sleep 2
done
[ "$n" = 1 ] || die "adb lists $n devices; this script needs the emulator to be the only one"
for _ in $(seq 120); do
  [ "$(adb shell getprop sys.boot_completed | tr -d '\r')" = 1 ] && break
  sleep 2
done
[ "$(adb shell getprop sys.boot_completed | tr -d '\r')" = 1 ] || die "the emulator has not finished booting"

# ---- the apps the scenarios use. The CI image's app list can't be checked beforehand: print what is there
say "packages the scenarios use"
installed=$(adb shell pm list packages | tr -d '\r')
: > "$ARTIFACT_DIR/packages.txt"
for app in "${NEEDED_APPS[@]}" "${OPTIONAL_APPS[@]}"; do
  if grep -qx "package:$app" <<< "$installed"; then
    echo "package:$app" | tee -a "$ARTIFACT_DIR/packages.txt"
  fi
done
missing=0
for app in "${NEEDED_APPS[@]}"; do
  if ! grep -qx "package:$app" <<< "$installed"; then
    printf 'android_ci: %s is not installed on this emulator image; the scenarios need it (Clock: com.google.android.deskclock, Settings: com.android.settings)\n' "$app" >&2
    missing=1
  fi
done
[ "$missing" = 0 ] || exit 1
for app in "${OPTIONAL_APPS[@]}"; do
  grep -qx "package:$app" <<< "$installed" || printf 'note: %s is not installed\n' "$app"
done

# ---- the agent's APKs (hashes from crates/ictl-android/src/agent.rs)
say "agent APKs"
"$PY" "$ROOT/tests/device/fetch_agent_apks.py" "$APK_DIR" > "$WORK/apks.env" || die "could not fetch the agent's APKs"
while IFS='=' read -r key value; do
  case $key in
    ICTL_U2_SERVER_APK|ICTL_U2_TEST_APK) export "$key=$value" ;;
  esac
done < "$WORK/apks.env"
[ -f "${ICTL_U2_SERVER_APK:-}" ] && [ -f "${ICTL_U2_TEST_APK:-}" ] || die "fetch_agent_apks.py did not name both APKs"

# ---- the binary
if [ ! -x "$BIN" ]; then
  say "cargo build"
  (cd "$ROOT" && cargo build --locked -p iphone-control)
fi
[ -x "$BIN" ] || die "no binary at $BIN"

# ---- the daemon
say "daemon (emulator:$AVD)"
ICTL_PLATFORM=android IPHONE_UDID="emulator:$AVD" \
  "$BIN" --socket "$SOCKET" --data-dir "$DATA" daemon > "$ARTIFACT_DIR/daemon.log" 2>&1 &
DAEMON_PID=$!

ctl() { "$BIN" --socket "$SOCKET" --data-dir "$DATA" "$@"; }

ready=0
start=$SECONDS
while [ $((SECONDS - start)) -lt "$READY_SECS" ]; do
  kill -0 "$DAEMON_PID" 2>/dev/null || { tail -n 40 "$ARTIFACT_DIR/daemon.log" >&2; die "the daemon exited before it was ready"; }
  if ctl status > "$ARTIFACT_DIR/status.txt" 2>&1 && grep -Eq '^State +Ready$' "$ARTIFACT_DIR/status.txt" \
     && grep -Eq '^Agent ready: yes$' "$ARTIFACT_DIR/status.txt"; then
    ready=1
    break
  fi
  sleep 2
done
cat "$ARTIFACT_DIR/status.txt" || true
if [ "$ready" != 1 ]; then
  tail -n 40 "$ARTIFACT_DIR/daemon.log" >&2 || true
  die "the daemon was not ready after ${READY_SECS} s"
fi
echo "ready after $((SECONDS - start)) s"

# ---- the scripts talk to this daemon only: its socket, `mcp --local`
export ICTL_BIN="$BIN --socket $SOCKET --data-dir $DATA"
export ICTL_SOCKET=$SOCKET
export MCP_CMD="$BIN --socket $SOCKET --data-dir $DATA mcp --local"
export SHOTS_DIR=$ARTIFACT_DIR/shots
unset IPHONE_CONTROL_URL IPHONE_CONTROL_INSTANCE ICTL_VIEWER ICTL_VIEWER_TOKEN MCP_URL EXPECT_UDID || true

rc=0
run() {
  local name=$1
  shift
  say "$name"
  # set -e is off for the pipeline's sake: the exit code is the script's, not tee's
  set +e
  "$PY" "$@" 2>&1 | tee "$ARTIFACT_DIR/$name.log"
  local code=${PIPESTATUS[0]}
  set -e
  echo "$name exit code: $code"
  [ "$code" = 0 ] || rc=1
}

run scenarios "$ROOT/tests/device/scenarios.py" --platform android
run tasks "$ROOT/tests/device/tasks.py" --platform android
if [ "${ICTL_CI_LOCK:-}" = 1 ]; then
  run scenarios-lock "$ROOT/tests/device/scenarios.py" --platform android --lock lock
fi

# the screen the run ended on, for whoever reads a failed run's artifacts (the scenarios keep no screenshots)
adb exec-out screencap -p > "$ARTIFACT_DIR/shots/end.png" 2>/dev/null || true

say "summary"
grep -h -E '^--- [0-9]+ checks' "$ARTIFACT_DIR"/scenarios*.log "$ARTIFACT_DIR/tasks.log" || true
ctl status > "$ARTIFACT_DIR/status-end.txt" 2>&1 || true
exit "$rc"
