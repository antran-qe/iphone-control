# Slack notifications and Android alerts — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A Slack Incoming Webhook channel for both daemons, and the Android daemon sending six kinds of alerts (device under test offline/back, auto-unlock off, adb needs trust, agent down/back, daemon restarted, AI task waiting).

**Architecture:** A new shared crate `ictl-notify` holds the channel settings, the senders (Bark, Telegram, Slack), the key-based dedup and the restart-marker state (moved from the iOS daemon). The iOS daemon keeps its events and words and calls the shared sender. The Android daemon gets its own `notify` module: events, an outbox on `Inner` that code without the `Daemon` pushes to, pure watchers for "device under test offline" and "agent down", and a flush that dedups and sends in the background.

**Tech Stack:** Rust 2024 workspace, tokio, reqwest 0.13 (features `form`, `rustls-no-provider` only — no `json` feature: the Slack body is serialised with `serde_json` and sent with an explicit `Content-Type`), serde.

**Spec:** `docs/superpowers/specs/2026-12-24-notifications-slack-android-design.md` (Vietnamese; binding).

## Global Constraints

- The repo is public: no serials, UDIDs, real device names, real webhook URLs, LAN IPs or emails in fixtures, docs, logs, tests or commits. Placeholders: `0A1B2C3D4E5F`, `emulator:ictl-ci`, `https://hooks.slack.com/services/T000/B000/XXXX`.
- The Slack webhook URL is a secret: never in a log line, `Debug`, error text, `status`, `doctor`, or a reply. reqwest errors are logged with `without_url()`.
- Variable names come from `ictl_protocol::env` constants; a test fails on `"ICTL_…"`-style literals in non-test code. New: `SLACK_WEBHOOK_URL` (`Kind::Notify`, `in_settings_file: true`).
- iOS behaviour is unchanged apart from Slack: same events, words, cooldowns, Bark group `"iPhone"`, run-state file `run-state.json`. Every existing iOS test stays and passes (moved tests keep their names and assertions).
- Android alerts never carry a serial; they name the device by model / AVD name as the daemon knows it (`DeviceInfo.name`), or "Android" / "no device".
- Sending never holds `Inner`'s lock and never blocks the daemon; shutdown gives pending sends up to 2 s.
- Gate, whole workspace, after every task: `cargo fmt -p <touched packages> -- --check`; `cargo clippy --workspace --all-targets --all-features --locked -- -D warnings` and the same without `--all-features`; `cargo test --workspace --all-features --locked`; `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --all-features --locked --document-private-items`; `python3 tests/check_regression_cases.py`.
- Commits by the user's git identity; no AI attribution; never touch a device.

## Review Focus

1. A webhook URL saved with surrounding spaces or a trailing newline in the env file → trimmed and used (Task 1 test `from_env_trims_and_reads_slack`).
2. A revoked webhook (Slack answers 404/410) → `send` counts 0 for Slack, logs once without the URL, the daemon goes on (Task 1 test `slack_failure_is_logged_without_url`).
3. Device names and task titles containing `&`, `<`, `>` → escaped in the Slack text, unchanged for Bark/Telegram (Task 1 test `slack_text_escapes_and_bolds_title`).
4. A flaky cable: the device under test drops and comes back within `OFFLINE_ALERT_MIN` over and over → no alert at all (Task 4 test `short_drops_never_alert`).
5. iOS and Android default instances share one data directory → Android's restart marker is a different file from iOS's `run-state.json` (Task 3 test `android_run_state_is_its_own_file`).

---

### Task 1: The `ictl-notify` crate: settings, senders, Slack, dedup

**Files:**
- Create: `crates/ictl-notify/Cargo.toml`, `crates/ictl-notify/src/lib.rs` (and submodules as you like), add to workspace `members` and `[workspace.dependencies]`.
- Modify: `crates/ictl-protocol/src/env.rs` (add `SLACK_WEBHOOK_URL` beside `BARK_KEY`, and its `var(...)` row).
- Test: in-crate `#[cfg(test)]`.

**Interfaces:**
- Produces:
  - `pub struct NotifyConfig { pub tg_bot_token: Option<String>, pub tg_chat_id: Option<String>, pub bark_server: String, pub bark_key: Option<String>, pub slack_webhook: Option<String> }` — `Clone`, `Default` (bark_server default `"https://api.day.app"`), manual `Debug` printing `<set>/<unset>` for every secret field including `slack_webhook`.
  - `impl NotifyConfig { pub fn from_env(get: impl Fn(&str) -> Option<String>) -> Self; pub fn channels(&self) -> usize; pub fn any(&self) -> bool }` — `channels` counts Telegram (token+chat), Bark (key), Slack (webhook).
  - `pub async fn send(cfg: &NotifyConfig, group: &str, title: &str, body: &str) -> usize` — `group` is Bark's `group` field.
  - `pub fn slack_text(title: &str, body: &str) -> String` — `*<title>*\n<body>` with `&`→`&amp;`, `<`→`&lt;`, `>`→`&gt;` in both parts.
  - `pub struct Dedup` (`Debug`, `Default`) with `pub fn should_send(&mut self, key: &'static str, cooldown: Option<Duration>, now: Instant) -> bool`, `pub fn clear(&mut self, key: &'static str)`, `pub fn was_sent(&self, key: &'static str) -> bool` — semantics exactly as `ictl-daemon/src/notify.rs` today (`None`: once until cleared; `Some(0)`: always; `Some(d)`: at least `d` apart).

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn slack_text_escapes_and_bolds_title() {
    assert_eq!(slack_text("A&B <x>", "1 > 0"), "*A&amp;B &lt;x&gt;*\n1 &gt; 0");
}
#[test]
fn from_env_trims_and_reads_slack() {
    let env = |k: &str| match k {
        "SLACK_WEBHOOK_URL" => Some("https://hooks.slack.com/services/T000/B000/XXXX".into()),
        _ => None,
    };
    let c = NotifyConfig::from_env(env);
    assert_eq!(c.slack_webhook.as_deref(), Some("https://hooks.slack.com/services/T000/B000/XXXX"));
    assert_eq!(c.channels(), 1);
    assert!(c.any());
}
#[test]
fn debug_never_shows_the_webhook() {
    let c = NotifyConfig { slack_webhook: Some("https://hooks.slack.com/services/T000/B000/XXXX".into()), ..Default::default() };
    let d = format!("{c:?}");
    assert!(!d.contains("hooks.slack.com") && d.contains("slack_webhook: \"<set>\""));
}
#[test]
fn dedup_keeps_todays_rules() { /* None: once until clear; Some(ZERO): always; Some(d): after d */ }
#[tokio::test]
async fn slack_is_posted_as_json() { /* local TcpListener: one POST, Content-Type application/json, body {"text":"*t*\nb"}, reply 200 → send(..) == 1 */ }
#[tokio::test]
async fn slack_failure_is_logged_without_url() { /* listener replies 404 → send == 0; captured log has "Slack" and not the URL path "T000/B000" */ }
```

`from_env` reads values already trimmed by the caller's `get` (`ictl_protocol::env::get` trims); the test's `env` closure stands in for it. Use the same names as the env constants (`ictl_protocol::env::SLACK_WEBHOOK_URL` etc.) in non-test code.

- [ ] **Step 2: Run them to see them fail** — `cargo test -p ictl-notify` → compile errors (crate empty).
- [ ] **Step 3: Implement.** Move `send`'s Telegram and Bark bodies from `crates/ictl-daemon/src/notify.rs` (keep 20 s timeout, `error_for_status`, `without_url()` logging, `ictl_l10n::log_trf!` words), replacing the Bark `"iPhone"` literal with `group`. Slack: `client.post(url).header(CONTENT_TYPE, "application/json").body(serde_json::json!({"text": slack_text(title, body)}).to_string())`, success on 2xx, failure logged as "Sending via Slack failed: {}" with `without_url()`. Do not change `ictl-daemon` yet (Task 2).
- [ ] **Step 4: Run** `cargo test -p ictl-notify` → PASS; then the whole gate.
- [ ] **Step 5: Commit** — `feat(notify): a shared notify crate with a Slack webhook channel`

---

### Task 2: The iOS daemon uses `ictl-notify` (and the restart marker moves there)

**Files:**
- Modify: `crates/ictl-daemon/Cargo.toml`, `src/config.rs` (NotifyConfig → `pub use ictl_notify::NotifyConfig`; `Config::from_env` builds it with `NotifyConfig::from_env(<its env reader>)`), `src/notify.rs` (`send` → `ictl_notify::send(cfg, "iPhone", ..)`; `Dedup` becomes a thin wrapper over `ictl_notify::Dedup` using `e.key()` and `cooldown(e)`), `src/watchdog.rs` (keep `Heartbeat` and `spawn`; the run-state part moves), `src/lib.rs` (startup mapping), `src/core.rs` if needed.
- Create: `crates/ictl-notify/src/run_state.rs` (moved code and its tests).
- Modify: `apps/iphone-control/src/status.rs` (`notify_test`: channel count via `cfg.channels()`, "no channel" text names `SLACK_WEBHOOK_URL` too), `apps/iphone-control/src/guide.rs` (`send_test` passes `"iPhone"`; nothing else in this task).

**Interfaces:**
- Consumes: Task 1.
- Produces (in `ictl_notify::run_state`): `pub enum RestartReason { Watchdog { silent_secs: u64 }, Unexpected }` (moved; `ictl_daemon::notify::RestartReason` re-exports it), `pub struct RunState` with `new(path)`, `is_clean_shutdown()`, `on_startup(notify_configured) -> Option<AbnormalRestart>`, `on_startup_at(now, pid, notify_configured)`, `mark_clean_shutdown()`, `mark_watchdog_exit_at(pid, silent_secs, now) -> bool` (and the non-`_at` form the watchdog thread uses); `pub struct AbnormalRestart { pub reason, pub previous_pid, pub recent, pub suppressed_by_cooldown: Option<u32>, pub alert: Option<RestartAlert> }`; `pub struct RestartAlert { pub reason: RestartReason, pub recent: u32, pub suppressed: u32 }`; `pub const ALERT_COOLDOWN: Duration` (30 min). `alert` is `Some` exactly when today's code sets `notify: Some(Event::DaemonRestarted{..})`, with the same three values.

- [ ] **Step 1: Move the run-state tests** (`first_start_and_clean_restart_never_alert`, `unexpected_exit_is_detected_and_reported_once_per_cooldown`, `watchdog_exit_is_distinguished_from_unexpected_exit_and_cleared_after_consumption`, `stale_suppressed_count_resets_after_long_stable_period`, `unconfigured_notify_still_reports_for_logs_without_consuming_cooldown`) into `run_state.rs`, asserting on `alert` instead of `notify` (same values). `a_beat_ends_the_silence` stays in `watchdog.rs`.
- [ ] **Step 2: Run** `cargo test -p ictl-notify run_state` → fails to compile.
- [ ] **Step 3: Move the code;** iOS `lib.rs` turns `incident.alert` into `notify::Event::DaemonRestarted { reason, recent, suppressed }` where it used `incident.notify`; `notify.rs`'s `cooldown` uses `ictl_notify::run_state::ALERT_COOLDOWN`. No word, key or cooldown changes.
- [ ] **Step 4: Run** the moved tests, then `cargo test -p ictl-daemon` (all iOS tests, including `lib.rs` restart tests and the NotifyConfig `Debug` test, unchanged in substance), then the gate.
- [ ] **Step 5: Commit** — `refactor(notify): the iOS daemon sends through ictl-notify`

---

### Task 3: Android alerts: events, outbox, flush; auto-unlock off, restart, task waiting

**Files:**
- Create: `crates/ictl-android-daemon/src/notify.rs` (+ `notify/tests.rs`).
- Modify: `crates/ictl-android-daemon/Cargo.toml` (dep `ictl-notify`), `src/config.rs` (`pub notify: ictl_notify::NotifyConfig` from `NotifyConfig::from_env(ictl_protocol::env::get)`; `pub fn run_state_file(&self) -> PathBuf` = `data_dir.join("android-run-state.json")`; test configs get `NotifyConfig::default()`), `src/core.rs` (`Inner.alerts: Alerts`; snapshot `notify_configured: cfg.notify.any()` set at construction; `Daemon::flush_alerts`), `src/server.rs` (startup restart check, unanswered listener, clean-shutdown mark, flush after each tick), `src/dispatch.rs` (flush after a request that held `Inner`), `src/unlock.rs` (`after_pin` pushes `UnlockDisabled`).

**Interfaces:**
- Consumes: Task 1 (`send`, `Dedup`, `NotifyConfig`), Task 2 (`RunState`, `RestartAlert`, `ALERT_COOLDOWN`).
- Produces:
  - `pub(crate) enum Event { DeviceOffline { minutes: u64, name: Option<String>, now_using: Option<String> }, DeviceOnline { minutes: u64, name: String, still_using: Option<String> }, UnlockDisabled, NeedsTrust, AgentDown { why: String }, AgentBack, DaemonRestarted { recent: u32, suppressed: u32 }, TaskWaiting { title: String, action: String } }`
  - `impl Event { pub(crate) fn key(&self) -> &'static str; pub(crate) fn cooldown(&self) -> Option<Duration>; pub(crate) fn title_body(&self, device: &str) -> (String, String); pub(crate) fn samples() -> Vec<Event>; pub(crate) fn sample_name(&self) -> &'static str }` — keys: `offline`, `online`, `unlock`, `trust`, `agent`, `agent-back`, `daemon`, `task-waiting`. Cooldowns: `NeedsTrust` → `None` (cleared by Task 4); `DaemonRestarted` → `Some(ALERT_COOLDOWN)`; all others → `Some(Duration::ZERO)` (their watchers already send once).
  - `#[derive(Default)] pub(crate) struct Alerts { outbox: Vec<Event>, pub(crate) dedup: ictl_notify::Dedup, /* Task 4 adds the watchers */ }` with `pub(crate) fn push(&mut self, e: Event)` and `pub(crate) fn take(&mut self) -> Vec<Event>`.
  - `impl Daemon { pub(crate) fn flush_alerts(&self, g: &mut Inner) }` — for each taken event: `dedup.should_send(key, cooldown, now)`, words built with `ictl_l10n::in_own_lang`, `device` = the controlled device's `info.name` or `"Android"`, one `tracing::info!` "Notification: {title}", then if `cfg.notify.any()` a spawned send `ictl_notify::send(&cfg, "Android", &title, &body)`; sends are awaited for at most 2 s on shutdown.
  - `pub` so the CLI can use them for `notify-test` (Task 5): `pub fn sample_events() -> Vec<(&'static str, String, String)>` in `ictl_android_daemon::notify` (name, title, body), words for `device = "Android"` unless a name is given: `pub fn sample_events_for(device: &str) -> ...`.

Words: zh + en in the iOS voice (`ictl_l10n::tr!/trf!`). Required content: `UnlockDisabled` says unlock by hand, check the PIN with `iphone-control passcode set`, then `iphone-control unlock-reset`; `NeedsTrust` says tap Allow on the phone and suggests "Disable adb authorization timeout" in Developer options; `DeviceOffline` with `now_using: Some(x)` names `x` as the device the agent uses now, with `None` says the daemon waits for it to come back, and with `name: None` says no Android device was found since the daemon started; `DeviceOnline` with `still_using: Some(x)` says the daemon keeps controlling `x`; `AgentDown` includes `why` cut to 200 chars; `TaskWaiting` cuts title and action to 80 chars, like iOS.

- [ ] **Step 1: Write the failing tests** (`notify/tests.rs` and the touched modules' tests)

```rust
#[test] fn every_event_has_a_sample_and_a_unique_key() { /* samples() covers all 8 variants once, keys unique */ }
#[test] fn words_name_the_device_and_never_a_serial() { /* title_body("Pixel 8a") contains "Pixel 8a"; no sample contains "0A1B2C3D4E5F" */ }
#[test] fn offline_says_which_device_the_agent_uses_now() {
    let (_, body) = Event::DeviceOffline { minutes: 10, name: Some("Pixel 8a".into()), now_using: Some("Pixel_9a-automation".into()) }.title_body("x");
    assert!(body.contains("Pixel_9a-automation"));
}
#[test] fn android_run_state_is_its_own_file() { /* cfg.run_state_file() ends with "android-run-state.json" and != data_dir.join("run-state.json") */ }
#[tokio::test] async fn a_wrong_pin_pushes_unlock_disabled() { /* fake keyguard path from tools/tests/unlock.rs: Wrong → outbox holds UnlockDisabled; Unsure with record → holds it; Unsure without record, NotTried, NotSubmitted, Unlocked → none */ }
#[tokio::test] async fn flush_without_channels_logs_and_sends_nothing() { /* default NotifyConfig: flush empties the outbox, no send spawned */ }
#[tokio::test] async fn an_unanswered_question_is_told() { /* tasks.unanswered() sender → TaskWaiting pushed with title/action */ }
#[tokio::test] async fn snapshot_says_whether_notify_is_configured() { /* cfg.notify with slack set → snapshot().notify_configured */ }
```

- [ ] **Step 2: Run** `cargo test -p ictl-android-daemon notify` → fail.
- [ ] **Step 3: Implement.** Startup in `server.rs::run`, after `Daemon::try_new`: `RunState::new(cfg.run_state_file()).on_startup(cfg.notify.any())`; a `Some(AbnormalRestart { alert: Some(a), .. })` pushes `DaemonRestarted { recent: a.recent, suppressed: a.suppressed }` and every abnormal restart is logged with `tracing::warn!`; `mark_clean_shutdown()` at the end of `run` after `tasks.shutdown()`. Spawn a listener on `daemon.tasks.unanswered()` that pushes `TaskWaiting` under the lock and flushes. Flush at the end of `tick` (after `publish`) and at the end of `handle` when the request held `Inner`.
- [ ] **Step 4: Run** the tests, then the gate.
- [ ] **Step 5: Commit** — `feat(android): alerts for auto-unlock off, abnormal restarts and waiting tasks`

---

### Task 4: Android watchers: device under test offline/back, agent down/back, needs trust

**Files:**
- Create: `crates/ictl-android-daemon/src/notify/watch.rs` (+ tests).
- Modify: `src/notify.rs` (`Alerts` gains `pub(crate) offline: OfflineWatch`, `pub(crate) agent: AgentWatch`), `src/core.rs` (call the watchers after `round`/`supervise` in `tick`; forget the agent count when `set_current` moves to another device id), `src/supervise.rs` (agent failures and readiness).

**Interfaces:**
- Consumes: Task 3 (`Event`, `Alerts`, `flush_alerts`).
- Produces:
  - `pub(crate) struct OfflineWatch` (`OfflineWatch::new(now: Instant)`), `pub(crate) fn observe(&mut self, now: Instant, after: Duration, current: Option<(&DeviceId, &str)>, chosen: Option<&DeviceId>, present: &dyn Fn(&DeviceId) -> bool) -> Option<Event>` — `current`: the controlled device id and name; `chosen`: pinned (`cfg.device`) or selected (`saved.selected`) id; `present`: the id is among `found.devices`.
  - `pub(crate) struct AgentWatch` with `pub(crate) fn failed(&mut self, why: &str) -> Option<Event>` (returns `AgentDown` exactly when the 3rd failure in a row is recorded), `pub(crate) fn ready(&mut self) -> Option<Event>` (resets; `AgentBack` only if `AgentDown` was returned), `pub(crate) fn forget(&mut self)`.

OfflineWatch rules (spec table, option (2)):
- The device under test is the last device controlled. It stays the device under test while gone, even when the daemon controls another device meanwhile.
- `after == 0`: never returns an event (offline alerts off) but keeps tracking.
- Gone (`!present(id)`) continuously for `after` → one `DeviceOffline { minutes, name: Some(its name), now_using: current name if current is another device }`.
- It comes back (`present` and controlled, or present at all) after an offline alert → one `DeviceOnline { minutes since it went, name, still_using: current name if the daemon controls another device }`; without an earlier alert → nothing.
- Present but not controlled, with another device controlled → the device under test becomes the controlled one (the user moved on); same when `chosen` names a device other than the one under test.
- No device controlled since the watch started, for `after` → one `DeviceOffline { name: None, now_using: None }`; the first device controlled afterwards gives `DeviceOnline` for it.

AgentWatch wiring: `failed` on a start that fails (`take_start`'s `Err` arm, with that error) and when the running agent is found lost (`AgentAction::Restart` or `machine.lost()`, with `stopped_answering()`); not on the maintenance-lease failure in `spawn_start`. `ready` on `Health::Ready`. `forget` when `set_current` changes to another device id (a reconnect of the same id keeps the count). NeedsTrust: after each round, `g.state == DeviceState::NeedsTrust` → push `NeedsTrust` (dedup `None` sends once); otherwise `alerts.dedup.clear("trust")`.

- [ ] **Step 1: Write the failing tests** (`watch.rs` tests use `Instant` arithmetic, no sleeping)

```rust
#[test] fn short_drops_never_alert() { /* gone 9 min, back, gone 9 min, back with after=10 min → no events */ }
#[test] fn gone_past_the_limit_alerts_once_naming_the_device_now_used() { /* Pixel controlled, gone; emulator controlled; at +10 min → DeviceOffline{name:Some("Pixel 8a"), now_using:Some("emu")}; at +20 → None */ }
#[test] fn back_after_an_alert_says_so_and_who_is_still_used() { /* → DeviceOnline{name:"Pixel 8a", still_using:Some("emu")}; then nothing */ }
#[test] fn back_before_the_limit_says_nothing() {}
#[test] fn a_device_the_user_chose_replaces_the_one_under_test() { /* chosen = emu while Pixel gone → no alert for Pixel later */ }
#[test] fn no_device_since_start_alerts_once() { /* → DeviceOffline{name:None, now_using:None}; first device controlled → DeviceOnline for it */ }
#[test] fn zero_limit_never_alerts() {}
#[test] fn three_failures_in_a_row_make_one_agent_down() { /* failed x2 → None; 3rd → AgentDown{why: last}; 4th → None; ready → AgentBack; ready again → None */ }
#[test] fn ready_between_failures_starts_the_count_over() {}
#[tokio::test] async fn a_lease_failure_is_not_an_agent_failure() { /* maintenance lease busy path in spawn_start → AgentWatch untouched */ }
#[tokio::test] async fn needs_trust_is_told_once_until_trusted() { /* fake adb: unauthorized only → one NeedsTrust over several ticks; authorized device → cleared; unauthorized again → told again */ }
#[tokio::test] async fn an_unauthorized_second_device_while_one_works_is_not_told() {}
```

- [ ] **Step 2: Run** → fail. **Step 3: Implement** (pure watchers first, then wiring in `tick`/`supervise`/`set_current`, using `fake_adb` for the daemon-level tests). **Step 4: Run** tests, then the gate.
- [ ] **Step 5: Commit** — `feat(android): alerts when the device under test or its agent goes away`

---

### Task 5: CLI: Slack in `setup`, Notify on Android, `notify-test` on Android

**Files:**
- Modify: `apps/iphone-control/src/guide.rs` (`notifications(env, force, platform)`, `notify_intro`, `notify_step`, Android step list and reconfigure items, tests), `apps/iphone-control/src/status.rs` (`notify_test` per `crate::cli_platform()`).

**Interfaces:**
- Consumes: Task 1 (`NotifyConfig`, `send`), Task 3 (`ictl_android_daemon::notify::sample_events_for`), `ictl_protocol::env::SLACK_WEBHOOK_URL`.

Behaviour:
- The channel menu gets a 4th entry `"Slack"` (zh "Slack（频道的 Incoming Webhook）", en "Slack (a channel's Incoming Webhook)"). Slack asks the URL with `crate::read_secret`; accepted only when it starts with `https://hooks.slack.com/` (else `bail!` with zh/en text saying it must be an Incoming Webhook URL starting with `https://hooks.slack.com/`). Choosing any channel clears the other channels' variables, `SLACK_WEBHOOK_URL` included; "None" clears all four. "Already configured" counts Slack.
- `notify_intro(Android)` lists what Android alerts are for (the six groups) instead of "skipped"; Android's step list and `--reconfigure` items include Notify again; on Android the step restarts the Android daemon on change and sends a test with group `"Android"`, on iOS with `"iPhone"`.
- `notify-test [event]` on Android: channels from `NotifyConfig::from_env(ictl_protocol::env::get)` over the env file as today; events from `sample_events_for(<controlled device name from the Android daemon's snapshot, else "Android">)`; titles prefixed `[test] ` / `[测试] `; unknown name → error listing Android sample names.

- [ ] **Step 1: Failing tests:** `slack_url_must_be_a_hooks_url` (validation fn, e.g. `fn slack_url_ok(&str) -> bool`, with `https://hooks.slack.com/services/T000/B000/XXXX` ok and `http://hooks.slack.com/...`, `https://example.com/...`, empty → not ok); `choosing_slack_clears_other_channels` (EnvFile in a temp dir); `android_setup_has_the_notify_step` (step list and reconfigure items contain Notify for Android; update the existing assertions that expected it absent and the `notify_intro` Android strings); `notify_test_on_android_uses_android_samples` (names list = Android keys).
- [ ] **Step 2: Run** `cargo test -p iphone-control guide status` → fail. **Step 3: Implement.** **Step 4: Run**, then the gate.
- [ ] **Step 5: Commit** — `feat(cli): Slack in setup, and notifications on Android`

---

### Task 6: Docs

**Files:** `website/en/guide/notifications.md`, `website/guide/notifications.md` (Slack: create an Incoming Webhook, paste in `setup`, placeholder URL; Android section with the six groups, option (2) behaviour and the "now using" note), `website/en/guide/configuration.md` + zh (`SLACK_WEBHOOK_URL`), `website/en/guide/cli.md` + zh (`notify-test` on Android), `SECURITY.md` + `website/*/guide/security.md` (the webhook URL is a secret, stored in the env file), `CHANGELOG.md` + `CHANGELOG.zh-CN.md` (Unreleased), `docs/dev/regression-cases.md` (new rows: Slack escaping/failure without URL, Android offline option (2), agent down after 3 failures, needs trust once, Android restart marker file, iOS behaviour unchanged) with test names so `tests/check_regression_cases.py` passes.

- [ ] **Step 1:** Write the pages. **Step 2:** `python3 tests/check_regression_cases.py` → `0 missing`. **Step 3:** grep the diff for anything that looks like a real URL token, serial or email → none. **Step 4: Commit** — `docs: Slack notifications and Android alerts`

---

### Task 7: Verification (controller)

- [ ] Gate on the branch head, plus `.venv/bin/python -m unittest discover -s tests/device -p 'test_*.py'`, `node --test tests/viewer/`, `cargo build --locked -p iphone-control && node tests/viewer/smoke.mjs --binary target/debug/iphone-control`, `python3 packaging/test_installer.py`, `python3 packaging/test_android_agent.py`.
- [ ] iOS paths: `git diff --stat main -- crates/ictl-daemon` shows only the notify/config/watchdog/lib changes of Task 2; the PR needs the `ios-change` label.
- [ ] With the user: they put their own Slack webhook in a throwaway env (a wrapper script, never echoed); `notify-test` on Android (emulator daemon) and on iOS reaches the channel; Android events seen for real where safe: agent down (force-stop the agent repeatedly on the Pixel with permission, or point the APK variables at a missing file on a throwaway data dir), device under test offline with `OFFLINE_ALERT_MIN=1` (the user unplugs the Pixel while the emulator runs) and back.
- [ ] iPhone (the user plugs it in): `tests/device/run.py` default steps on the branch and on main, `notify-test` through Slack.
- [ ] Restore everything (daemons by PID, agent stopped, throwaway dirs and the webhook deleted, brew service running).
