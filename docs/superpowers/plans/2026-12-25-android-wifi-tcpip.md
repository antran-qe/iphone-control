# 4c: Android Wi-Fi over `adb tcpip` Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** `iphone-control wifi on|off|list` works on Android: one USB plug turns on `adb tcpip`, the agent then runs over Wi-Fi so pulling the cable never interrupts a session, and several instances each keep their own phone over Wi-Fi.

**Architecture:** The agent's `am instrument -w` shell runs on the phone's Wi-Fi connection once Wi-Fi is on; inputs always go over that connection, reads (screenshot, tree, status, MJPEG) go over USB while it is plugged and are retried once over the agent's connection if their stream breaks. A shared per-device record (`<root>/android-devices/wifi/`) says which phones were turned on here; network endpoints without one are ignored. The daemon reconnects remembered addresses, re-enables tcpip once when a phone that lost it is plugged in, and waits 30 s before switching away from a Wi-Fi phone that blinked out.

**Tech Stack:** Rust 2024, tokio, the crate's own adb-server client (`crates/ictl-android/src/adb`), the daemon's `fake_adb` for tests.

**Spec:** `docs/superpowers/specs/2026-12-25-android-wifi-tcpip-design.md` (Vietnamese). Read it before your task; section numbers (§N) below refer to it.

## Global Constraints

- Never put a real serial, UDID, device name, AVD name (other than `ictl-ci`), LAN IP, Wi-Fi name, email or account in code, tests, docs or commit messages. Placeholders: serial `0A1B2C3D4E5F`, address `192.0.2.10:5555` (second phone `192.0.2.11:5555`), emulator `emulator:ictl-ci`.
- Port is always `5555` (`WIFI_PORT`). No setting for it.
- Every user-facing string goes through `ictl_l10n::tr!`/`trf!` with Chinese first, English second, in the voice of the strings around it.
- No change to iOS crates (`ictl-daemon`, `ictl-device`, `ictl-wda`, `ictl-ax`, `ictl-sign`, `ictl-unlock`, `ictl-webinspector`, `ictl-video`) and none to `ictl-tasks`. `ictl-protocol` may only gain things, never change them; this plan expects no protocol change at all.
- Inputs are sent once, never retried (crate rule in `u2.rs`/`surface.rs`). Only reads may be retried, once.
- Never call the `adb` binary; use the adb-server protocol through `ictl_android::adb::Adb`.
- Tests never reach the host's adb server or a device: daemon tests use `crate::fake_adb::FakeAdb`, `ictl-android` tests use the fakes already in `adb/tests.rs` and `u2/tests.rs`.
- Commits: conventional prefix (`feat(android):`, `test(android):`, `docs:`), no AI attribution, no `--author`, never change git identity.
- Regression rows: append to `docs/dev/regression-cases.md` starting at **420**, one row per behaviour the task adds, same column format as rows 415–419 (Chinese, `[Android Wi-Fi]` tag, the unit tests that pin it). `python3 tests/check_regression_cases.py` must pass after every task.
- Gate before a task is reported done (from the worktree root, after `source ~/.cargo/env`): `cargo fmt -- --check`; `cargo clippy --workspace --all-targets --all-features --locked -- -D warnings`; `cargo test -p <crates touched> --all-features --locked`.

## Review Focus

1. A phone at the remembered address that is now a *different* phone (DHCP gave the IP to someone else): the daemon must disconnect it, never control it, and stop auto-reconnecting there until the phone is plugged in again (§2) — test in Task 6.
2. The cable pulled while a screenshot or tree read is in flight: the read is retried once on the agent's connection and succeeds; a tap in flight is never re-sent (§4) — tests in Task 2.
3. Two instances, each pinned to its own Wi-Fi phone: neither reconnects, re-enables or controls the other's phone (§5) — test in Task 6.
4. `wifi off` for a phone that is offline (only its id given): the record goes, nothing hangs waiting for the phone, the reply says the port closes at the phone's next reboot (§8) — test in Task 5.
5. The cable plugged back while the agent runs over Wi-Fi: no agent restart, no request refused as "the connection changed", only the read route moves (§4) — test in Task 4.

---

### Task 1: adb Wi-Fi verbs and the Wi-Fi helpers

**Files:**
- Modify: `crates/ictl-android/src/adb/mod.rs` (new methods on `Adb`)
- Create: `crates/ictl-android/src/wifi.rs` (and `pub mod wifi;` in `crates/ictl-android/src/lib.rs`)
- Test: `crates/ictl-android/src/adb/tests.rs`, unit tests at the bottom of `wifi.rs`

**Interfaces:**
- Produces (in `ictl_android::adb::Adb`):
  - `pub async fn connect(&self, addr: &str) -> Result<(), AdbError>` — `host:connect:<addr>`; `Ok` when adb answers `connected to …` or `already connected to …`; anything else is `AdbError::Failed(<adb's words>)`.
  - `pub async fn disconnect(&self, addr: &str) -> Result<(), AdbError>` — `host:disconnect:<addr>`; `Ok` also when adb says the address isn't connected (`no such device`).
  - `pub async fn tcpip(&self, target: impl Into<AdbTarget>, port: u16) -> Result<(), AdbError>` — opens service `tcpip:<port>` on `target`, reads to the end; `Ok` when the text contains `restarting in TCP mode`, else `Failed(text)`.
  - `pub async fn usb(&self, target: impl Into<AdbTarget>) -> Result<(), AdbError>` — service `usb:`; `Ok` when the text contains `restarting in USB mode`, else `Failed(text)`.
- Produces (in `ictl_android::wifi`):
  - `pub const WIFI_PORT: u16 = 5555;`
  - `pub const IP_CMD: &str = "ip -f inet addr show wlan0";`
  - `pub const TCP_PORT_PROP: &str = "service.adb.tcp.port";`
  - `pub fn parse_ipv4(ip_output: &str) -> Option<std::net::Ipv4Addr>` — the first `inet A.B.C.D/NN` that isn't `127.*`.
  - `pub fn address(ip: Ipv4Addr) -> String` — `"<ip>:5555"`.
  - `pub fn is_network_serial(serial: &str) -> bool` — `host:port` where host parses as an IPv4/IPv6 address or a hostname and port as `u16`; `false` for `emulator-5554`, a USB serial and a paired TLS service name.
  - `pub fn is_paired_tls(serial: &str) -> bool` — contains `._adb-tls-`.

- [ ] **Step 1: Write the failing tests**

In `adb/tests.rs`, following the file's existing fake-server pattern:
- `connect_sends_host_connect_and_accepts_connected` — server expects `host:connect:192.0.2.10:5555`, answers `connected to 192.0.2.10:5555`; `assert!(adb.connect("192.0.2.10:5555").await.is_ok())`.
- `connect_accepts_already_connected` — answer `already connected to 192.0.2.10:5555` → `Ok`.
- `connect_failure_carries_adbs_words` — answer `failed to connect to '192.0.2.10:5555': Connection refused` → `Err(AdbError::Failed(m))` with `m.contains("Connection refused")`.
- `disconnect_of_an_unknown_address_is_ok` — server FAILs with `no such device '192.0.2.10:5555'` → `Ok`.
- `tcpip_opens_the_service_on_the_target` — expects `host:transport-id:7` then `tcpip:5555`, writes `restarting in TCP mode port: 5555\n`, closes → `Ok`; a reply of `error: closed` → `Err(Failed)`.
- `usb_opens_the_service` — `usb:` + `restarting in USB mode\n` → `Ok`.

In `wifi.rs` tests:
- `parse_ipv4_reads_the_wlan_address` — input `"30: wlan0: <BROADCAST,MULTICAST,UP,LOWER_UP> mtu 1500\n    inet 192.0.2.10/24 brd 192.0.2.255 scope global wlan0\n"` → `Some(Ipv4Addr::new(192,0,2,10))`.
- `parse_ipv4_is_none_without_an_address` — `"Device \"wlan0\" does not exist.\n"` and `""` → `None`.
- `parse_ipv4_skips_loopback` — a `127.0.0.1/8` line before `192.0.2.10/24` → the latter.
- `network_serials_are_told_apart` — `is_network_serial`: `"192.0.2.10:5555"` true, `"[2001:db8::1]:5555"` true, `"0A1B2C3D4E5F"` false, `"emulator-5554"` false, `"adb-0A1B2C3D4E5F-abc._adb-tls-connect._tcp"` false; `is_paired_tls` true only for the last.

- [ ] **Step 2: Run them to see them fail**

Run: `cargo test -p ictl-android --lib -- adb::tests::connect adb::tests::disconnect adb::tests::tcpip adb::tests::usb wifi::`
Expected: compile errors (methods and module missing).

- [ ] **Step 3: Implement the four `Adb` methods and `wifi.rs` as specified above**

`connect`/`disconnect` use `Adb::host`; `tcpip`/`usb` use `Adb::open` and read the stream to its end with a 10 s bound (adbd closes the stream when it restarts).

- [ ] **Step 4: Run the tests to see them pass**

Run: `cargo test -p ictl-android --lib --all-features --locked`
Expected: all pass.

- [ ] **Step 5: Commit**

```bash
git add crates/ictl-android/src/adb crates/ictl-android/src/wifi.rs crates/ictl-android/src/lib.rs
git commit -m "feat(android): adb connect, disconnect, tcpip and usb"
```

---

### Task 2: Reads over USB, inputs over the agent's connection

**Files:**
- Modify: `crates/ictl-android/src/u2.rs`, `crates/ictl-android/src/surface.rs`
- Test: `crates/ictl-android/src/u2/tests.rs`, `crates/ictl-android/src/surface/tests.rs`
- Modify: `docs/dev/regression-cases.md` (row for the read retry)

**Interfaces:**
- Produces:
  - `U2Client::set_read_target(&self, read: Option<AdbTarget>)` — interior (`Mutex`); `None` or a value equal to the agent target means "reads go to the agent target".
  - `AndroidSurface::set_read_target(&mut self, read: Option<AdbTarget>)` — sets its own and its client's.
  - `AndroidSurface::read_target(&self) -> AdbTarget` — the read route now (the agent target when none is set).
- Classification (§4):
  - **Reads**, routed to the read target, retried **once** on the agent target when the first attempt fails with `U2Error::Transport(_)` (agent client) or any `AdbError` (shell): `U2Client::{status, source, screenshot, find_focused, element_attr, element_text, device_info}`; surface shell reads `window_dump`, `read_display`, `read_ime`, the `IME_SHOWN_CMD` read. A read the agent itself refused (`U2Error::Agent`) is not retried.
  - **Inputs and session calls**, always on the agent target, never retried: `new_session`, `settings`, `tap`, `tap_count`, `long_press`, `press_keycode`, `set_value`, `swipe`, `held_swipe`, `tap_sequence`; surface `input text`, `AndroidOps::shell` (arbitrary commands count as acts), `install`.

- [ ] **Step 1: Write the failing tests** (use the fakes those test files already have; the fake must record which transport each stream was opened on)

`u2/tests.rs`:
- `reads_go_to_the_read_target_when_set` — client on transport 2 (agent), `set_read_target(Some(transport 1))`; `screenshot()` → the stream was opened on transport 1 only.
- `a_read_whose_stream_breaks_is_retried_once_on_the_agent_target` — transport 1 closes the stream mid-answer; `source()` returns the XML served on transport 2; exactly two streams opened, 1 then 2.
- `a_read_refused_by_the_agent_is_not_retried` — transport 1 answers HTTP 500 with an agent error → `Err(U2Error::Agent{..})`, one stream only.
- `inputs_always_go_to_the_agent_target` — with a read target set, `tap(10, 20)` opens its stream on transport 2.
- `a_failed_input_is_never_retried` — transport 2 closes mid-answer on `tap` → error with `delivery() == Delivery::Sent`, one stream only.

`surface/tests.rs`:
- `shell_reads_follow_the_read_target` — after `set_read_target(Some(t1))`, a `tree()` runs `GEOMETRY_CMD` on t1.
- `typing_goes_to_the_agent_target` — `input text` runs on the agent target even with a read target set.

- [ ] **Step 2: Run them to see them fail**

Run: `cargo test -p ictl-android --lib -- u2::tests surface::tests`
Expected: compile errors (`set_read_target` missing).

- [ ] **Step 3: Implement `set_read_target`/`read_target` and route each call as classified above**

One private helper per layer (`U2Client::read_call`, a surface `read_shell`) does "read target, then once on the agent target"; update the module docs of `u2.rs` and `surface.rs`, which today say nothing is retried, to say reads are retried once across routes and inputs never.

- [ ] **Step 4: Run the tests to see them pass**

Run: `cargo test -p ictl-android --lib --all-features --locked`
Expected: all pass.

- [ ] **Step 5: Add the regression row, check, commit**

Row 420: a read cut by a pulled cable fails the tool / an input is sent twice → reads retried once on the agent's connection, inputs never; tests named above.

```bash
python3 tests/check_regression_cases.py
git add crates/ictl-android/src docs/dev/regression-cases.md
git commit -m "feat(android): reads follow USB, inputs stay on the agent's connection"
```

---

### Task 3: Wi-Fi records, which network endpoints count, which endpoint the agent uses

**Files:**
- Create: `crates/ictl-android-daemon/src/wifi.rs` (module root, `mod records;` only for now) and `crates/ictl-android-daemon/src/wifi/records.rs`; `mod wifi;` in `lib.rs`
- Modify: `crates/ictl-android-daemon/src/config.rs` (`wifi_dir`), `crates/ictl-android-daemon/src/devices.rs`
- Test: unit tests in `records.rs` and `devices.rs`
- Modify: `docs/dev/regression-cases.md`

**Interfaces:**
- Produces:
  - `Config::wifi_dir(&self) -> PathBuf` = `self.devices_dir().join("wifi")`.
  - `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub(crate) struct WifiRecord { pub(crate) id: String, pub(crate) address: String, pub(crate) enabled_at: u64 }` (`id` = `DeviceId::to_string()`, `address` = `"<ip>:5555"`, `enabled_at` = Unix seconds).
  - `pub(crate) struct WifiRecords { dir: PathBuf }` with:
    - `pub(crate) fn new(dir: PathBuf) -> Self`
    - `pub(crate) fn load_all(&self) -> Vec<WifiRecord>` — every `*.json` in `dir`; a missing dir is empty; an unreadable or unparsable file is skipped with a `tracing::debug!`.
    - `pub(crate) fn get(&self, id: &DeviceId) -> Option<WifiRecord>`
    - `pub(crate) fn save(&self, r: &WifiRecord) -> std::io::Result<()>` — creates `dir`, writes `<lease_file_name(id)>.json` through a temp file in the same dir and `rename`.
    - `pub(crate) fn remove(&self, id: &DeviceId) -> std::io::Result<bool>` — `true` when a file was removed.
  - In `devices.rs`:
    - `Found` gains `pub ignored_wifi: Vec<String>` (the serials dropped by `admit_network`, for `devices` to mention; never put into `warnings`/`state_reason`, so no alert carries an address).
    - `pub fn admit_network(found: &mut Found, records: &[WifiRecord])` — for each `DeviceId::Real` device, drop every endpoint where `wifi::is_network_serial(serial)` and no record has that `id` with `address == serial`; paired TLS endpoints (`is_paired_tls`) stay; a device left with no endpoint is removed from `devices` (and its `props`); each dropped serial goes to `ignored_wifi`. Emulators are never touched.
    - `pub fn agent_endpoint<'a>(device: &'a Device, wifi: Option<&WifiRecord>, keep: Option<(&str, Option<u64>)>) -> &'a Endpoint` — `keep` (serial, transport) when that endpoint is still listed; else the endpoint whose serial is `wifi.address`; else `&device.endpoints[0]` (cable first, as today).
    - `pub fn read_endpoint(device: &Device) -> Option<&Endpoint>` — the endpoint with `usb == true`.

- [ ] **Step 1: Write the failing tests**

`records.rs` (temp dirs via `tempfile`, as other daemon tests do):
- `save_then_get_round_trips` — save `{id:"0A1B2C3D4E5F", address:"192.0.2.10:5555", enabled_at: 1_800_000_000}`, `get(&DeviceId::Real("0A1B2C3D4E5F".into()))` equals it; the file name is `lease_file_name(id) + ".json"`.
- `remove_reports_whether_there_was_one` — `remove` → `true`, again → `false`, `get` → `None`.
- `load_all_skips_garbage_and_survives_a_missing_dir` — dir absent → empty; one good file + one `not json` file → one record.
- `save_leaves_no_temp_file` — after `save`, the dir holds exactly one file.

`devices.rs`:
- `network_endpoint_without_a_record_is_ignored` — real device with endpoints `[("0A1B2C3D4E5F", usb), ("192.0.2.10:5555", net)]`, no records → only the USB endpoint stays; `ignored_wifi == ["192.0.2.10:5555"]`.
- `network_endpoint_with_its_record_counts` — same device, record `{id:"0A1B2C3D4E5F", address:"192.0.2.10:5555"}` → both stay, `ignored_wifi` empty.
- `a_record_for_another_address_does_not_admit_this_one` — record address `192.0.2.11:5555` → `192.0.2.10:5555` dropped.
- `a_phone_only_on_unadmitted_wifi_disappears` — device with only `192.0.2.10:5555`, no record → removed from `devices` and `props`.
- `paired_tls_endpoints_stay_without_a_record` — endpoint `adb-0A1B2C3D4E5F-abc._adb-tls-connect._tcp` stays.
- `agent_endpoint_keeps_the_one_it_runs_on` — endpoints usb + wifi, record set, `keep = Some(("0A1B2C3D4E5F", None))` → the USB endpoint.
- `agent_endpoint_prefers_wifi_when_turned_on` — `keep = None`, record set → the Wi-Fi endpoint; no record → the USB endpoint.
- `agent_endpoint_falls_back_when_the_kept_one_is_gone` — `keep = Some(("192.0.2.10:5555", None))`, only USB listed → USB.
- `read_endpoint_is_the_cable` — usb+wifi → usb; wifi only → `None`.

- [ ] **Step 2: Run them to see them fail**

Run: `cargo test -p ictl-android-daemon --lib -- wifi::records devices::tests`
Expected: compile errors.

- [ ] **Step 3: Implement as specified**

- [ ] **Step 4: Run them to see them pass**

Run: `cargo test -p ictl-android-daemon --lib --all-features --locked`
Expected: all pass (existing tests unchanged: `admit_network` isn't called from the round yet).

- [ ] **Step 5: Regression rows, check, commit**

Rows: 421 network endpoint not turned on here is ignored (paired TLS kept); 422 a record file per phone shared by every instance.

```bash
python3 tests/check_regression_cases.py
git add crates/ictl-android-daemon/src docs/dev/regression-cases.md
git commit -m "feat(android): Wi-Fi records and which network connections count"
```

---

### Task 4: The daemon keeps the agent on its connection and moves only the read route

**Files:**
- Modify: `crates/ictl-android-daemon/src/core.rs` (`Current`, `round`, `control`, `publish`), `crates/ictl-android-daemon/src/supervise.rs` (`Agent`, `supervise`, `take_start`, `mjpeg_route`), `crates/ictl-android-daemon/src/dev.rs` (`Dev::set_read_target`)
- Test: `crates/ictl-android-daemon/src/core/tests.rs` (and `supervise.rs` tests if the existing machine tests live there)
- Modify: `docs/dev/regression-cases.md`

**Interfaces:**
- Consumes: `devices::{admit_network, agent_endpoint, read_endpoint}`, `WifiRecords` (Task 3); `AndroidSurface::set_read_target` (Task 2).
- Produces:
  - `Current` keeps `serial`/`transport_id` as **the agent's connection** (doc comment changes: not "a cable first" any more) and gains `pub(crate) read: Option<(String, Option<u64>)>` — the USB endpoint while plugged, else `None`.
  - `Current::read_target(&self) -> AdbTarget` — `read` when set, else the agent connection.
  - `Dev::set_read_target(&mut self, t: Option<AdbTarget>)` — `Agent(s)` forwards; `Fake(f)` records it (add `FakeDevice::read_target()` accessor or a field in `ictl_android::fake` — only if that crate's fake lacks one; keep it test-only).
  - `Daemon` gains `pub(crate) wifi: WifiRecords` built from `cfg.wifi_dir()`.

Behaviour (§4):
- `round()` loads `self.wifi.load_all()` once per round and calls `devices::admit_network(&mut found, &records)` before `pick`.
- `control()` picks the agent endpoint with `agent_endpoint(device, record, keep)` where `keep` is the current agent connection when the device is the same; the agent is reset (`g.agent.reset()`, state `WdaStarting`) **only** when the device changed or the kept connection is gone — not when only `read` changed.
- After `control()`, the running agent's surface gets `set_read_target(current.read_target())` when `read` differs from what it had.
- `endpoint_id` / `attachment` change only with the agent connection (`Conn::of` stays on `serial`/`transport_id`), so a plug or unplug doesn't refuse requests made before it.
- Snapshot `link`: `Link::Usb` when `read` is `Some`, else the link of the agent connection (`Wifi` for a network/TLS serial).
- `MjpegRoute.target` = `current.read_target()`; `MjpegRoute` gains nothing else — a different target is a different route, so a stream open on USB ends on unplug and the page reconnects on Wi-Fi.
- **Shell end is a lost agent:** `Agent` gets `ended: Arc<AtomicBool>` set by the drain task before it wakes the round; `supervise()` treats a running agent whose `ended` is set as `Health::NotRunning` (dropped, started again at once through `AgentMachine`) instead of health-checking it. Log line stays as today.

- [ ] **Step 1: Write the failing tests** (in `core/tests.rs`, with `FakeAdb` endpoints and the test `Launch` the file already uses)

- `pulling_the_cable_keeps_the_agent_on_wifi` — record for `0A1B2C3D4E5F` at `192.0.2.10:5555`; endpoints USB (transport 1) + Wi-Fi (transport 2); after the agent is up its connection is transport 2 and its read target transport 1; `fake.set([wifi only])`, round → same agent id (no new launch), `endpoint_id` unchanged, read target now the agent target, snapshot `link == Some(Link::Wifi)`.
- `plugging_the_cable_back_moves_only_reads` — from Wi-Fi only, add the USB endpoint → no new launch, `endpoint_id` unchanged, read target transport 1, `link == Some(Link::Usb)`.
- `wifi_lost_with_the_cable_in_restarts_on_usb` — agent on Wi-Fi, Wi-Fi endpoint removed → the agent is reset and the next launch targets the USB transport.
- `without_a_record_the_agent_stays_on_the_cable` — USB + an (unadmitted) network endpoint, no record → launch on USB; the network serial is in `found.ignored_wifi`.
- `a_request_made_before_unplug_is_not_refused` — take `endpoint_id` with both endpoints, unplug, a request with `expect_endpoint` = that id is admitted (not the "connection changed" refusal).
- `a_shell_that_ends_starts_the_agent_again_at_once` — the test launch's shell ends; within one round the agent is started again (no three missed checks).
- `the_picture_follows_the_read_route` — `mjpeg_route().target` is transport 1 with the cable, transport 2 after unplug.

- [ ] **Step 2: Run them to see them fail**

Run: `cargo test -p ictl-android-daemon --lib -- core::tests::pulling core::tests::plugging core::tests::wifi_lost core::tests::without_a_record core::tests::a_request_made core::tests::a_shell_that_ends core::tests::the_picture`
Expected: compile errors or failures.

- [ ] **Step 3: Implement the behaviour above**

- [ ] **Step 4: Run the daemon's whole suite**

Run: `cargo test -p ictl-android-daemon --all-features --locked`
Expected: all pass, the existing core/supervise/mjpeg tests included.

- [ ] **Step 5: Regression rows, check, commit**

Rows: 423 replugging the cable restarted a working agent → only the read route moves; 424 unplug refused requests made before it → `endpoint_id` follows the agent's connection; 425 an agent whose shell ended waited ~30 s (three missed checks) → started again at once.

```bash
python3 tests/check_regression_cases.py
git add crates/ictl-android-daemon/src crates/ictl-android/src/fake.rs docs/dev/regression-cases.md
git commit -m "feat(android): the agent stays on its connection, reads follow the cable"
```

---

### Task 5: `wifi on`, `wifi off`, `wifi list` on Android (daemon and CLI)

**Files:**
- Modify: `crates/ictl-android-daemon/src/wifi.rs` (handlers), `crates/ictl-android-daemon/src/dispatch.rs` (route `Wifi`/`WifiList` like `SelectDevice`, remove them from the refused list and from `not_on_android` if listed there), `crates/ictl-android-daemon/src/select.rs` (`list_devices_text` mentions `found.ignored_wifi`), `crates/ictl-android-daemon/src/fake_adb.rs`
- Modify: `apps/iphone-control/src/main.rs` (drop `Command::Wifi` from `ios_only_name`; `WifiAction` `about` strings say phone, not iPhone; update the test at ~line 972 that expects `Some("wifi")`)
- Test: `crates/ictl-android-daemon/src/wifi.rs` tests (or `wifi/tests.rs`), `apps/iphone-control/src/main.rs` tests
- Modify: `docs/dev/regression-cases.md`

**Interfaces:**
- Consumes: Task 1 verbs and helpers, Task 3 `WifiRecords`, Task 4 `Current`.
- Produces:
  - `Daemon::wifi_admitted(&self, req: &Request, queued_at: Instant, ctx: CallCtx, admission: &ictl_tasks::Admission) -> Response` — the `select_admitted` pattern (lock with admission, `admit`, then the handler, then `publish`).
  - `Daemon::wifi_on(&self, g: &mut Inner, query: Option<&str>) -> Result<String, String>`
  - `Daemon::wifi_off(&self, g: &mut Inner, query: Option<&str>) -> Result<String, String>`
  - `Daemon::wifi_list(&self, g: &Inner) -> String`
  - `async fn enable_on(adb: &Adb, usb: &AdbTarget, id: &DeviceId) -> Result<String, String>` (in `wifi.rs`, shared with Task 6): read `IP_CMD` → `parse_ipv4` (none → error "the phone isn't on Wi-Fi"); `getprop TCP_PORT_PROP` ≠ `5555` → `adb.tcpip(usb, WIFI_PORT)` then wait ≤ 10 s for the device to be listed again on USB; `adb.connect(addr)`; wait ≤ 10 s for `addr` to be listed as `device`; `getprop ro.serialno` on `addr` must equal `id` else `adb.disconnect(addr)` and error; returns `addr`.
- `FakeAdb` additions: `host:connect:<addr>` and `host:disconnect:<addr>` answered from a script (`FakeAdb::on_connect(addr, Result<FakeEndpoint, String>)`: on success the endpoint is added to the list and pushed to trackers; `disconnect` removes it); services `tcpip:<port>` and `usb:` answered `restarting in TCP mode port: <port>` / `restarting in USB mode` and recorded; `FakeAdb::services() -> Vec<String>` lists the device services opened (`tcpip:5555`, `usb:`) in order. The module doc lists the new answers.

Behaviour (§3, §8, §9):
- Target choice mirrors iOS `wifi_target` (`crates/ictl-daemon/src/wifi.rs`): the query (id, or a name as `select` resolves it) → else the device controlled → else the single USB device → else "specify the device". `wifi off` also accepts the id of a phone that isn't connected, or the only record.
- Scope and lease: a pinned instance (`cfg.device`) only its own device (iOS words, Android device); the lease is this instance's or taken with `claim_for_switch` for the length of the call; held by another instance → its name in the error.
- `wifi on` refuses an emulator (`DeviceId::Emulator`) and a phone not on USB in `device` state, each with its reason. On success: save the record; if the device is the one controlled, reset the agent and set `current` to the Wi-Fi endpoint so the next round starts the agent there; return the three sentences of §3 step 9 (enabled + address, security reminder, reboot/IP-change limit).
- `wifi off`: remove the record first; `adb.disconnect(addr)`; if the phone is reachable (USB, else Wi-Fi) `adb.usb(target)`; reply "turned off"; if the phone was controlled only over Wi-Fi, add that it is now offline; if `usb:` couldn't be sent, add that port 5555 closes at the phone's next reboot. Never waits for an offline phone.
- `wifi list`: records in scope, one line each `<id> · <address> · <connected over Wi-Fi | not reachable | held by <instance>>`; none → "Wi-Fi is off for every device" in the iOS wording.
- Task admission is `ictl-tasks`' (unchanged): `wifi on` refused while an AI task runs, `wifi off` not.

- [ ] **Step 1: Write the failing tests**

Daemon (`FakeAdb` with USB endpoint `0A1B2C3D4E5F` transport 1 answering `IP_CMD` with an `inet 192.0.2.10/24` line and `getprop service.adb.tcp.port` empty; `on_connect("192.0.2.10:5555", Ok(endpoint transport 2 with ro.serialno 0A1B2C3D4E5F))`):
- `wifi_on_turns_on_tcpip_connects_and_saves_the_record` — reply contains `192.0.2.10:5555` and the 5555/LAN warning; `services() == ["tcpip:5555"]`; `WifiRecords::get` → address `192.0.2.10:5555`.
- `wifi_on_skips_tcpip_when_the_phone_is_already_on_5555` — port prop `5555` → `services()` empty, record saved.
- `wifi_on_refuses_a_phone_off_wifi` — `IP_CMD` prints `Device "wlan0" does not exist.` → error, no record, no service.
- `wifi_on_refuses_another_phone_at_that_address` — connected endpoint reports serial `0F0F0F0F0F0F` → error, `disconnect` sent, no record.
- `wifi_on_refuses_an_emulator` — `emulator:ictl-ci` → error naming emulators, nothing sent.
- `wifi_on_restarts_the_agent_on_wifi` — controlled device; after `wifi_on` and one round the launch targets transport 2.
- `wifi_on_on_a_pinned_instance_refuses_another_device` — `cfg.device = Some("0A1B2C3D4E5F")`, query `0B0B0B0B0B0B` → error, nothing sent.
- `wifi_on_refuses_a_device_held_by_another_instance` — lease held by instance `qa2` → error contains `qa2`.
- `wifi_off_removes_the_record_disconnects_and_closes_the_port` — `services()` ends with `usb:`; record gone.
- `wifi_off_of_an_offline_phone_returns_at_once` — no endpoints, query `0A1B2C3D4E5F`, record present → record gone, reply mentions the next reboot, completes under 1 s.
- `wifi_list_shows_each_record_and_its_state` — two records (`192.0.2.10:5555` connected, `192.0.2.11:5555` not listed) → two lines with the two states; no records → the "off for every device" line.
- `devices_mentions_ignored_wifi_connections` — an unadmitted `192.0.2.10:5555` → `list_devices_text` says it is ignored and to run `iphone-control wifi on`.

CLI (`main.rs` tests):
- change the existing assertion to `assert_eq!(ios_only_name(Cli::try_parse_from(["iphone-control", "wifi"]).unwrap().command.as_ref()), None)`.

- [ ] **Step 2: Run them to see them fail**

Run: `cargo test -p ictl-android-daemon --lib -- wifi:: devices_mentions && cargo test -p iphone-control --bin iphone-control -- ios_only`
Expected: compile errors or failures.

- [ ] **Step 3: Implement the handlers, the routing, the fake additions and the CLI change**

- [ ] **Step 4: Run the suites**

Run: `cargo test -p ictl-android-daemon -p iphone-control --all-features --locked`
Expected: all pass.

- [ ] **Step 5: Regression rows, check, commit**

Rows: 426 `wifi on` on Android (tcpip skipped when already on, serial checked, emulator refused, warning shown); 427 `wifi off` closes the port and never waits for an offline phone; 428 `wifi list`; 429 `devices` names ignored Wi-Fi connections.

```bash
python3 tests/check_regression_cases.py
git add crates/ictl-android-daemon/src apps/iphone-control/src/main.rs docs/dev/regression-cases.md
git commit -m "feat(android): wifi on, off and list"
```

---

### Task 6: Reconnect, re-enable on plug-in, the 30 s wait, the offline sentence

**Files:**
- Create: `crates/ictl-android-daemon/src/wifi/keeper.rs` (`mod keeper;` in `wifi.rs`)
- Modify: `crates/ictl-android-daemon/src/core.rs` (`Inner` gains `pub(crate) keeper: Keeper`; `round` calls it; `pick` call gets the wait), `crates/ictl-android-daemon/src/devices.rs` (`pick` parameter), `crates/ictl-android-daemon/src/config.rs` (`wifi_handoff: Duration`), `crates/ictl-android-daemon/src/notify.rs` + `notify/watch.rs` (`DeviceOffline` gains `wifi: bool`)
- Test: `keeper.rs` tests, `core/tests.rs`, `devices.rs` tests, `notify/tests.rs`
- Modify: `docs/dev/regression-cases.md`

**Interfaces:**
- Consumes: `enable_on`, `WifiRecords`, `Adb::connect/disconnect` (Tasks 1, 3, 5).
- Produces:
  - `pub(crate) struct Keeper` (per-record state: next attempt time, backoff step, `stopped_until_usb: bool`, `last_connect_failed: bool`, `reenabled_on: Option<u64>` (the USB transport id it re-enabled on), a running re-enable `Option<JoinHandle<Result<String,String>>>`).
  - `Keeper::due(&mut self, now: Instant, records: &[WifiRecord], found: &Found, mine: &dyn Fn(&DeviceId) -> bool) -> Vec<String>` — the addresses to `connect` now: record in scope (`mine`), address not listed, not `stopped_until_usb`, `now ≥ next`. Backoff 10 s, 20 s, 40 s, then 60 s; reset on success.
  - `Keeper::connected(&mut self, addr: &str, outcome: ConnectOutcome)` with `pub(crate) enum ConnectOutcome { Ok, Failed, OtherPhone }` — `OtherPhone` sets `stopped_until_usb` (cleared when that device is next seen on USB).
  - `Keeper::should_reenable(&self, id: &DeviceId, usb_transport: Option<u64>, wifi_listed: bool, agent_started_on_this_usb: bool, task_open: bool) -> bool` — true when a record exists, `wifi_listed` is false, the last connect failed, `reenabled_on != usb_transport`, and (`!agent_started_on_this_usb` or `!task_open`).
  - `devices::pick` gains `wait_for: Option<&DeviceId>`: when set and that device isn't found, returns `Pick::Offline(id.clone())` instead of moving to another device.
  - `Config::wifi_handoff: Duration` from `ictl_protocol::env::WIFI_HANDOFF_SECS`, default 30 s, same parsing and cap as `crates/ictl-daemon/src/config.rs:229` (copy the logic; don't depend on the iOS crate).
  - `Event::DeviceOffline { minutes, name, now_using, wifi: bool }` — with `wifi` the body gains the §7 sentence (zh/en); `notify-test`'s sample keeps `wifi: false`.

Behaviour (§5–§7):
- Each round, outside the device lock (spawned like the agent start, results taken next round): `connect` every `Keeper::due` address bounded by `devices::ADB_TIMEOUT`, then `getprop ro.serialno` on it; mismatch → `disconnect` + `ConnectOutcome::OtherPhone` + one `tracing::warn!`. Log only the first failure and the recovery per address. `mine(id)` = pinned to it, or (not restricted and no other instance holds its lease, as `registry::reservations`/`lease::holder` say).
- Re-enable: when the controlled device is on USB and `should_reenable(…)`, spawn `enable_on`; don't start the agent on USB while it runs (supervise skips `spawn_start` for that round); on success update the record if the IP changed, set `reenabled_on`, log `"re-enabled Wi-Fi for <name>"` (event log only, no notification); on "not on Wi-Fi" do nothing more until the next plug or until no task is open.
- Wait: the round passes `wait_for = Some(held)` to `pick` while the held device has a record, isn't found, and was last seen less than `cfg.wifi_handoff` ago; only matters for an unpinned, unselected instance.
- Offline alert: `watch.rs` sets `wifi: true` when the device gone has a record.

- [ ] **Step 1: Write the failing tests**

`keeper.rs`:
- `due_returns_missing_addresses_in_scope_only` — two records, one `mine`, one not; neither listed → only the first.
- `due_backs_off_10_20_40_60` — after `Failed` four times, `due` is empty until now+10 s, +20 s, +40 s, +60 s, and stays at 60 s.
- `other_phone_stops_reconnecting_until_usb` — `OtherPhone` → `due` empty however late; once `found` lists the device on USB → due again.
- `reenable_once_per_usb_connection` — true for transport 1 the first time, false after `reenabled_on = Some(1)`, true again for transport 3.
- `reenable_waits_for_no_task_once_the_agent_started` — `agent_started_on_this_usb = true, task_open = true` → false; `task_open = false` → true; `agent_started_on_this_usb = false, task_open = true` → true.

`devices.rs`:
- `pick_waits_for_a_wifi_phone_instead_of_switching` — found has only `0B0B0B0B0B0B`, `current = 0A1B2C3D4E5F`, `wait_for = Some(0A1B2C3D4E5F)` → `Pick::Offline(0A1B2C3D4E5F)`; `wait_for = None` → `Pick::Device(0B0B0B0B0B0B)`.

`core/tests.rs`:
- `a_remembered_address_is_reconnected` — record, phone not listed; after a round `FakeAdb` saw `host:connect:192.0.2.10:5555`.
- `a_different_phone_at_the_address_is_dropped_and_left_alone` — `on_connect` gives serial `0F0F0F0F0F0F` → `host:disconnect:192.0.2.10:5555`, not controlled, no further connect on later rounds.
- `two_pinned_instances_reconnect_only_their_own` — instance A pinned to `0A1B2C3D4E5F` (record `192.0.2.10:5555`), B pinned to `0B0B0B0B0B0B` (record `192.0.2.11:5555`); A's rounds connect only `.10`.
- `plugging_a_phone_that_lost_tcpip_reenables_it` — record, connect fails, phone appears on USB with port prop empty → `services() == ["tcpip:5555"]`, then the agent launches on the Wi-Fi transport, not on USB first.
- `reenable_updates_a_changed_address` — USB `IP_CMD` now `192.0.2.12` → record address `192.0.2.12:5555`.
- `a_wifi_phone_that_blinks_out_is_waited_for` — default instance controlling the Wi-Fi phone, another phone present; the Wi-Fi phone vanishes → still not switched after a round within 30 s (use a short `wifi_handoff` in the test config), switched after it.

`notify/tests.rs`:
- `offline_wifi_phone_says_to_plug_in_once` — `DeviceOffline{ wifi: true, .. }` English body ends with exactly: `If the phone restarted or changed networks, its Wi-Fi connection (adb tcpip) is gone: plug it in by USB once and the daemon turns Wi-Fi back on.`; `wifi: false` body unchanged byte for byte from today.

- [ ] **Step 2: Run them to see them fail**

Run: `cargo test -p ictl-android-daemon --lib -- wifi::keeper pick_waits core::tests::a_remembered core::tests::a_different core::tests::two_pinned core::tests::plugging_a_phone core::tests::reenable core::tests::a_wifi_phone notify::tests::offline_wifi`
Expected: compile errors or failures.

- [ ] **Step 3: Implement the keeper, the round wiring, the wait and the alert sentence**

- [ ] **Step 4: Run the daemon's whole suite**

Run: `cargo test -p ictl-android-daemon --all-features --locked`
Expected: all pass.

- [ ] **Step 5: Regression rows, check, commit**

Rows: 430 remembered addresses reconnected with backoff; 431 another phone at the remembered address dropped and left alone until USB; 432 plug-in re-enables tcpip once (not mid-task after the agent started); 433 30 s wait before switching away from a Wi-Fi phone; 434 offline alert for a Wi-Fi phone says to plug in once.

```bash
python3 tests/check_regression_cases.py
git add crates/ictl-android-daemon/src docs/dev/regression-cases.md
git commit -m "feat(android): reconnect, re-enable on plug-in, wait before switching"
```

---

### Task 7: Docs and changelog

**Files:**
- Create: `docs/android-wifi.md` (English; how to turn on, pull the cable, several phones each with an instance, what happens on reboot or IP change, `wifi off`, the security note, AI tasks: turn Wi-Fi on before a task or while it is paused/taken over)
- Modify: `CHANGELOG.md` and `CHANGELOG.zh-CN.md` (`[Unreleased]` → New: Android Wi-Fi; Upgrade notes: a manual `adb connect <ip>:5555` is ignored until `iphone-control wifi on` is run once with the cable)
- Modify: `docs/decisions.md` — `## D33：Android Wi-Fi（4c）：agent 跑在 Wi-Fi 连接上，读走 USB，只认 wifi on 打开的连接（2026-12-25）` with the A/B choice and the four rulings of the spec (read retry, re-enable timing, tasks gate, manual connect)
- Modify: `docs/dev/wifi.md` — one line at the top pointing Android readers to `docs/android-wifi.md`

- [ ] **Step 1: Write the docs** (placeholders only: `192.0.2.10`, `0A1B2C3D4E5F`)

- [ ] **Step 2: Check**

Run: `python3 tests/check_regression_cases.py && RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --all-features --locked --document-private-items`
Expected: both pass.

- [ ] **Step 3: Commit**

```bash
git add docs CHANGELOG.md CHANGELOG.zh-CN.md
git commit -m "docs: Android Wi-Fi over adb tcpip"
```

---

### Task 8 (controller, not a subagent): full gate and device check

- [ ] Full gate (the list in the project memory: fmt, clippy ×3, workspace tests, rustdoc, regression and Cargo.lock checks, device py tests, viewer node tests and smoke, installer and android-agent tests).
- [ ] Pixel over Wi-Fi, **only with the user's permission** and with the user present: `wifi on` → a run of taps and screenshots while the cable is pulled (measure the gap, count taps landed once) → plug back (no agent restart in the log) → `host:disconnect` with the cable in (agent back on USB within 10 s) → `wifi off` (port closed: `getprop service.adb.tcp.port` empty). Restore: agents stopped, `wifi off`, rotation and `stay_on_while_plugged_in` as found, brew service running, `select auto`.
- [ ] Emulator `--ignored` suite still passes (no Wi-Fi on the emulator; checks nothing regressed on the cable path).
