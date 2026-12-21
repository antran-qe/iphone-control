# Android support — Giai đoạn 3b (MCP theo nền tảng, instance Android, test và CI emulator) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Người dùng dùng được Android đầy đủ như iOS qua các đường sau:
- `iphone-control instance add --platform android`, `setup` và `mcp --instance`;
- MCP nói đúng về Android;
- `tests/device/*.py --platform android` chạy được;
- một job CI chạy scenario trên emulator.

Đồng thời đóng các việc 3a để lại, và iOS không đổi gì.

**Architecture:** Spec mục 5.1, 5.11, 5.14, 7 và 8 (hàng 3), cộng các mục để lại trong ledger 3a.
- **Tín hiệu nền tảng.**
  - Protocol không thêm trường nào.
  - Trường `DaemonSnapshot.instance.registry` vốn cho biết "daemon này đọc registry nào".
  - Daemon Android sẽ báo đúng registry của nó là `…/instances-android`. Hiện nó báo `…/instances`, tức sai sự thật, vì restricted mode của nó quét `instances-android`.
  - Một hàm duy nhất trong `ictl-protocol` suy nền tảng từ trường đó. MCP, CLI và `instance add` đều dùng hàm này.
- **CLI.**
  - `instance::resolve` tìm instance có tên trong cả hai registry.
  - Nó đặt `ICTL_PLATFORM` tường minh cho mỗi instance có tên, kể cả `ios`. Nhờ vậy instance iOS có tên không thừa hưởng `ICTL_PLATFORM=android` từ file env dùng chung.
- **MCP.**
  - Khi `initialize`, MCP hỏi `Request::Daemon` (timeout 3 s).
  - Nếu không hỏi được, nó dùng `ICTL_PLATFORM` của chính process, rồi mới tới iOS.
  - Bộ hướng dẫn và mô tả tool cho iOS giữ nguyên từng byte.
- **Các việc 3a để lại** đều sửa trong crate Android. `ictl-tasks` không bị đụng.

**Tech Stack:**
- Rust: workspace hiện có, không thêm dependency.
- Python: `tests/device` chỉ dùng stdlib, trừ các script đã import `mcp`.
- GitHub Actions: `reactivecircus/android-emulator-runner@v2`, `actions/cache@v5`.

**Spec:** `docs/superpowers/specs/2026-12-19-android-support-design.md`.
- Plan 3a: `docs/superpowers/plans/2026-12-20-android-phase3a-daemon.md`.
- Ledger 3a (rulings R1–R34, các mục để lại): `../iphone-control-android-daemon/.superpowers/sdd/2026-12-20-android-phase3a-daemon/progress.md` và `final-review-findings.md`.
- Nghiên cứu cho plan này: `/private/tmp/claude-502/s/186127852986/scratchpad/research-3b-{mcp,cli,tests-ci,carries}.md`. Đây chỉ là tài liệu tham khảo. Plan này mới là thứ ràng buộc.

**Branch:** `feat/android-mcp-platform`, tách từ `main` (`42afb64`). Worktree `../iphone-control-android-3b`.

**Phạm vi.**
- **Không làm (đã có plan riêng hoặc thuộc phase 4):**
  - Viewer Android (plan kế tiếp). Lỗi `major_version()` ở `ictl-viewer/src/stream.rs:38` và `events.rs:542`, chỗ đọc Android 16 thành iOS 16, thuộc plan viewer.
  - Mở khóa bằng mã, `doctor`, Wi-Fi, thông báo, đóng gói APK trong release (phase 4).
- **Không đổi wording dùng chung:** `DeviceState::describe()` (R5).
- **Issue riêng, không làm ở đây:** ẩn chữ đã gõ trong task log cho cả hai nền tảng. Plan này chỉ che phía Android (Task 7).

## Global Constraints

- **Đường dẫn iOS không đổi** (spec 5.0): `crates/ictl-daemon`, `crates/ictl-device`, `crates/ictl-wda`, `crates/ictl-ax`, `crates/ictl-sign`, `crates/ictl-unlock`, `crates/ictl-webinspector`, `crates/ictl-video`. Mỗi task kết thúc bằng `git diff --quiet main -- <các đường dẫn đó>` (exit 0).
- **Crate dùng chung: chỉ thêm. Plan này chỉ đụng các crate sau:** `ictl-protocol`, `ictl-mcp`, `ictl-update`, `apps/iphone-control`, cùng tài liệu và `tests/`.
  - Không đụng `ictl-tasks`, `ictl-types`, `ictl-ui`, `ictl-viewer`, `ictl-l10n`, `ictl-fs`, `ictl-imaging`.
  - Không thêm biến thể vào `Request`, `Response`, `Data`, `Link`, `DeviceState`.
  - Không thêm trường vào `DaemonSnapshot`, `StatusData`, `DeviceInfo`, `ListedDevice`, `InstanceIdentity`.
  - Đổi một hàm có sẵn chỉ khi mọi đầu ra của iOS giữ nguyên. Test phải khóa điều đó lại.
- **Chữ iOS không đổi.**
  - `ictl_mcp::instructions()`, `tools()` và `tools_with()` giữ nguyên nội dung.
  - Mọi chữ CLI in ra cho một instance iOS cũng giữ nguyên.
  - Ngoại lệ duy nhất là spec 5.11: với instance biết chắc là iOS, `press_button` `back`/`recents` bị MCP từ chối trước khi gửi.
- **Required tests trên iPhone.** PR này đụng `ictl-mcp`, `ictl-protocol`, `ictl-update` và `apps/`, nên phải qua `run.py` ×5, `scenarios.py` và `compare.py` trên iPhone (`CONTRIBUTING.md` "Required tests"). Làm ở Task 12, khi người dùng cắm máy.
- **Lệnh bắt buộc trước mỗi commit Rust:**
  - `cargo fmt -p ictl-protocol -p ictl-mcp -p ictl-update -p ictl-android -p ictl-behavior -p ictl-android-daemon -p iphone-control -- --check`
  - `cargo clippy --workspace --all-targets --all-features --locked -- -D warnings`
  - `cargo clippy --workspace --all-targets --locked -- -D warnings`
  - `cargo test --workspace --all-features --locked`
  - `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --all-features --locked --document-private-items`. Bài học từ CI của 3a (08c7dc1): link rustdoc tới kiểu chỉ có trong `cfg(test)` làm hỏng lệnh này.
  - `python3 tests/check_regression_cases.py && python3 -m unittest discover -s tests/device -p 'test_*.py'`
  - `git diff --quiet main -- <đường dẫn iOS>`
- **Chuỗi trả về.**
  - Viết song ngữ bằng `ictl_l10n::tr!`/`trf!`, tiếng Trung trước, tiếng Anh sau.
  - Bản tiếng Anh không được có ký tự CJK. Test giống `english_tool_definitions_have_no_chinese` (`crates/ictl-mcp/src/tests.rs:286`).
  - Chữ Android thay danh từ trong câu iOS tương ứng, giữ nguyên cấu trúc câu.
- **Không gửi lại input.** Input đã `Sent` hoặc `Unknown` mà lỗi thì không gửi lại, kể cả qua đường khác. Lỗi trả ra mang đúng `Delivery`/`FailureStage` đã có.
- **Id thiết bị Android:**
  - Máy thật là `ro.serialno`. Emulator là `emulator:<AVD>`.
  - Biến chọn thiết bị vẫn là `IPHONE_UDID`.
  - Không bao giờ dùng serial `emulator-5554` làm id.
- **Biến môi trường:**
  - Tên mới khai báo trong `ictl_protocol::env` và dùng qua hằng số. Lint `the_code_uses_the_names_from_here`.
  - Thư viện `ictl-android/src` không đọc biến môi trường (R9).
- **Fixture và tài liệu không chứa dữ liệu cá nhân:**
  - Không có tên tài khoản, email, số điện thoại, tên Wi-Fi, serial thật hay IP LAN.
  - Placeholder là `0A1B2C3D4E5F` / `192.0.2.10`.
  - Tên AVD trong CI là `ictl-ci`.
- **Không thao tác cấm trên thiết bị:**
  - Không `locksettings`. Không đổi mã khóa, tài khoản, Wi-Fi hay tùy chọn nhà phát triển. Không gõ vào màn hình lạ.
  - Không reboot emulator cục bộ (nó có PIN).
  - Test trên thiết bị chạy trên emulator. Pixel chỉ dùng ở Task 12, khi người dùng cho phép.
- **Commit và CI:**
  - Commit bằng git identity của người dùng, message dạng `type(scope): mô tả`. Không có `Co-Authored-By` hay dòng ghi AI.
  - Action trong workflow ghim theo major tag như các job hiện có. `dtolnay/rust-toolchain@1.99.1`.

## Review Focus

1. **Chữ MCP của iOS bị đổi ngoài ý muốn.** Hướng dẫn hoặc mô tả tool của iOS lệch dù chỉ một byte. → Test `ios_text_is_byte_identical_to_the_old_functions` ở Task 5.
2. **Instance iOS có tên chạy nhầm daemon Android.** Nguyên nhân: file env dùng chung có `ICTL_PLATFORM=android` vì instance mặc định là Android. Kỳ vọng: instance iOS có tên luôn chạy iOS. → Test `a_named_ios_instance_stays_ios_when_the_default_is_android` ở Task 1.
3. **Daemon chưa chạy lúc `initialize`.** Lúc đó MCP dùng chữ iOS. Daemon Android lên sau thì `list_tools` lần sau phải ra chữ Android. Daemon iOS không bao giờ bị hiện chữ Android. → Test `list_tools_asks_again_while_the_platform_is_unknown` ở Task 5.
4. **Trùng tên giữa hai registry, hoặc xóa nhầm thư mục.**
   - `instance add` trùng tên giữa hai nền tảng.
   - `instance remove --purge` của instance Android xóa nhầm thư mục.
   - `update` thay binary dưới chân một daemon Android đang chạy.

   → Test `a_name_taken_on_either_platform_is_refused`, `purging_an_android_instance_removes_only_its_own_directory` ở Task 3, và `an_update_stops_and_restarts_android_instances_too` ở Task 3.
5. **Gõ chữ có `\n` hỏng giữa chừng.** Phần sau bị gửi lại, hoặc phần đã gửi bị gửi lần nữa. → Test `a_failed_part_stops_the_rest_and_is_never_resent` ở Task 7.

---

### Task 1: Nền tảng trong `ictl-protocol`: registry Android, `resolve` hai registry, nhận diện daemon

**Files:**
- Create: `crates/ictl-protocol/src/platform.rs`
- Modify: `crates/ictl-protocol/src/lib.rs` (thêm `pub mod platform;`), `crates/ictl-protocol/src/instance.rs` (thêm hàm; sửa `resolve` theo quy tắc dưới đây), `crates/ictl-protocol/src/snapshot.rs` (thêm một method), `apps/iphone-control/src/main.rs:488-509` (bỏ `enum Platform`/`fn platform` riêng, dùng của protocol), `crates/ictl-update/src/envfile.rs:104-120` (nếu `load_into_process` truyền `registry_dir` vào `resolve`)
- Test: `crates/ictl-protocol/src/instance.rs` (mod tests), `crates/ictl-protocol/src/platform.rs` (mod tests)

**Interfaces:**
- Produces:
  - `pub enum Platform { Ios, Android }`. Có `Default` = `Ios`, `Display` ("ios"/"android"), `Copy`, `Eq`.
  - `Platform::from_setting(v: Option<&str>) -> Result<Platform, String>`. `None`/`""`/`"ios"` cho ra `Ios`; `"android"` cho ra `Android`; giá trị khác lỗi với đúng chữ hiện có ở `main.rs:496-509`.
  - `pub const ANDROID_REGISTRY: &str = "instances-android";`
  - `pub fn android_registry_dir(ios_registry: &Path) -> PathBuf`, bằng `ios_registry.with_file_name(ANDROID_REGISTRY)`.
  - `instance::android_paths_for(root: &Path, name: &str) -> (PathBuf, PathBuf)`. Trả `(<root>/instances-android/<name>, <runtime>/iphone-control/instances-android/<name>/ctl.sock)`, theo cùng quy tắc với `paths_for` (`instance.rs:519`).
  - `instance::find(ios_registry: &Path, name: &str) -> io::Result<Option<(Platform, Registered)>>`, tìm ở cả hai registry. Có ở cả hai thì trả `Err` (`InvalidData`) và nêu hai file.
  - `instance::name_taken(ios_registry: &Path, name: &str) -> io::Result<Option<Platform>>`. Tính cả `.pending` của cả hai bên.
  - `DaemonSnapshot::platform(&self) -> Platform`. Trả `Android` khi `self.instance` có `registry.file_name() == Some(ANDROID_REGISTRY)`, còn lại `Ios`.
- Consumes: không có.

- [ ] **Step 1: Viết test hỏng.**
  - `platform.rs`:
    - `the_setting_reads_as_before`: `None`, `""` và `"ios"` cho `Ios`; `"android"` cho `Android`; `"wp"` cho `Err`.
    - `a_daemon_is_android_by_the_registry_it_reads`: snapshot có `instance.registry = /x/instances-android` thì là `Android`; có `/x/instances` thì là `Ios`; không có `instance` thì là `Ios`.
  - `instance.rs`:
    - `find_looks_in_both_registries`
    - `a_name_in_both_registries_is_an_error`
    - `name_taken_counts_pending_on_both_sides`
    - `android_paths_are_beside_the_ios_ones`: data dir kết thúc bằng `instances-android/<name>`, socket nằm dưới `instances-android/<name>/ctl.sock`.
    - `a_named_android_instance_resolves_with_platform_android`: `resolve` cho một đăng ký Android đặt `ICTL_SOCKET`, `ICTL_DATA_DIR`, `IPHONE_UDID` theo file và `ICTL_PLATFORM=android`.
    - `a_named_ios_instance_stays_ios_when_the_default_is_android`: file env dùng chung có `ICTL_PLATFORM=android`, `resolve` một instance iOS có tên phải cho `ICTL_PLATFORM=ios`.
    - `the_default_instance_keeps_its_platform_setting`: instance mặc định vẫn lấy `ICTL_PLATFORM` từ file env, như hiện nay.
  - Test có sẵn `the_default_instance_reads_its_settings_as_before` và `config_dir_and_named_paths_pin_existing_resolution` phải giữ nguyên, không sửa.
- [ ] **Step 2: Chạy `cargo test -p ictl-protocol`.** Kỳ vọng: FAIL vì chưa có các hàm.
- [ ] **Step 3: Cài đặt.**
  - `resolve`: tìm bằng `find`.
    - Instance iOS có tên: thêm `(PLATFORM, "ios")` vào lớp settings, ghi đè giá trị từ file dùng chung.
    - Instance Android: thêm `(PLATFORM, "android")`.
    - Chữ lỗi "There is no instance named X" giữ nguyên.
  - `registry_dir()` giữ nguyên chữ ký. Registry Android luôn suy ra từ nó.
  - Trong `main.rs`, `Command::Daemon` dùng `Platform::from_setting(env PLATFORM)`.
- [ ] **Step 4: Chạy các lệnh bắt buộc** (Global Constraints). Kỳ vọng: PASS, đường dẫn iOS rỗng.
- [ ] **Step 5: Commit** `feat(protocol): instances on either platform resolve with their platform`

### Task 2: Daemon Android: báo registry của mình, kiểm tra anchor (R10), tôn trọng chỗ đặt trước (R11)

**Files:**
- Modify: `crates/ictl-android-daemon/src/core.rs:204-215` (`identity`), `crates/ictl-android-daemon/src/registry.rs` (`check_instance`, `restricted`, `android_registry_dir` dùng hàm của protocol), `crates/ictl-android-daemon/src/config.rs:57-77` (thêm `pub anchor: Option<Anchor>`; đọc anchor lỗi thì trả lỗi, không `.ok()`)
- Test: `crates/ictl-android-daemon/src/registry.rs` (mod tests), `crates/ictl-android-daemon/tests/server.rs`

**Interfaces:**
- Consumes: `ictl_protocol::platform::{ANDROID_REGISTRY, android_registry_dir}` và `instance::android_paths_for` (Task 1).
- Produces:
  - `InstanceIdentity.registry` của daemon Android = `android_registry_dir(cfg.registry)`.
  - `registry::check_instance(cfg: &Config) -> Result<(), String>` kiểm tra theo thứ tự: anchor, rồi device/id, rồi `at_home`.

- [ ] **Step 1: Viết test hỏng** (`registry.rs`):
  - `the_daemon_reports_the_android_registry`: `identity().registry` kết thúc bằng `instances-android`.
  - `named_instance_refused_when_this_process_has_another_registry`
  - `named_instance_refused_when_this_process_has_another_data_root`
  - `default_instance_checks_the_anchor_too`
  - `named_instance_without_anchor_must_be_at_home`: data dir phải là `<root>/instances-android/<name>`; `<root>/instances/<name>` bị từ chối.
  - `unreadable_anchor_refuses_to_start`
  - `default_instance_leaves_a_device_reserved_by_a_named_android_instance` (R11): `Scan::reserved_by(udid)` có trong `instances-android/` thì instance mặc định không tự chọn thiết bị đó.

  Mọi test tiêm `Config.anchor`, không đọc anchor thật của máy.
- [ ] **Step 2: Chạy `cargo test -p ictl-android-daemon registry`.** Kỳ vọng: FAIL.
- [ ] **Step 3: Cài đặt.**
  - So anchor bằng một bản chép của `check_anchor` (`ictl-protocol/src/instance.rs:139-161`), nhận `anchor`, `&cfg.registry`, `&cfg.root`. Giữ nguyên chữ lỗi.
  - Chép vào crate Android là cách làm của 3a (D6). Không tách hàm trong protocol.
  - Sửa test cũ trong `tests/server.rs` đang dùng `data/instances/<name>` cho instance Android có tên sang `data/instances-android/<name>`.
- [ ] **Step 4: Chạy các lệnh bắt buộc.** Kỳ vọng: PASS.
- [ ] **Step 5: Commit** `feat(android-daemon): report the android registry and check the anchor like iOS`

### Task 3: `instance add/list/remove/check --platform android` và `update` cho cả hai registry

**Files:**
- Modify: `apps/iphone-control/src/instance_cmd.rs` (cả họ lệnh), `crates/ictl-update/src/fleet.rs:196-250` (`inventory` quét thêm `instances-android`; `lock_registry` giữ một khóa `<ios registry>/registry.lock`), `apps/iphone-control/src/completions*.rs` (nếu completion liệt kê cờ của `instance add`)
- Test: `apps/iphone-control/src/instance_cmd.rs` (mod tests), `crates/ictl-update/src/fleet.rs` (tests với `Machine` giả)

**Interfaces:**
- Consumes: `Platform`, `find`, `name_taken`, `android_registry_dir`, `android_paths_for`, `DaemonSnapshot::platform()` (Task 1); `ictl_android_daemon::devices::discover` (`devices.rs:106`); `ictl_android_daemon::devices::device_label` (`devices.rs:160`).
- Produces: `instance add <name> --device <id> [--platform ios|android]`. Mặc định là `ios`; mọi đường iOS giữ nguyên.

Quy tắc cho `--platform android` (khác iOS ở `instance_cmd.rs:237-470`):
- Đăng ký vào `instances-android/<name>.env`, với `paths_for` = `android_paths_for`.
- Port, tên và UDID phải duy nhất trên cả hai registry.
- Lần đầu ghi anchor như iOS (`:388`).
- Kiểm tra thiết bị bằng `devices::discover`, thay cho usbmuxd. `--force` bỏ qua bước này như iOS.
- Bỏ `check_anisette`.
- Bỏ `PinCurrent`. Thay vào đó, khi instance mặc định cũng là Android (`snapshot.platform()`), từ chối nếu `snapshot.device.udid` trùng thiết bị mới. Đây là cùng câu chữ với iOS `:270-276`.
- Instance mặc định khác nền tảng thì bỏ qua `default_state`, cho cả hai chiều.
- Cài service theo tên như iOS (`service::instance_install`). `wait_started` giữ nguyên các điều kiện.
- `instance check <name>` dùng `find`, nên service của instance Android không bị bỏ qua.
- `instance list` gộp cả hai registry. Nhãn thiết bị Android dùng `devices::device_label`; nhãn iOS giữ nguyên.
- `instance remove`: `purge_target` nhận `<root>/instances-android/<name>` cho instance Android và chỉ thư mục đó. Bỏ `end_recorded` (WDA) với Android.

- [ ] **Step 1: Viết test hỏng.**
  - `a_name_taken_on_either_platform_is_refused`
  - `an_android_instance_is_written_to_its_own_registry_with_android_paths`
  - `adding_across_platforms_skips_the_default_daemon_pin`
  - `an_android_instance_refuses_the_default_android_daemon_s_current_device`
  - `instance_check_finds_an_android_registration`
  - `purging_an_android_instance_removes_only_its_own_directory`
  - `the_list_labels_android_devices_as_android`
  - Trong `fleet.rs`: `an_update_stops_and_restarts_android_instances_too`.

  Test của `apps` dùng thư mục tạm và các hàm thuần (tách phần quyết định ra khỏi I/O nếu cần). Không gọi service hay adb thật.
- [ ] **Step 2: Chạy `cargo test -p iphone-control instance && cargo test -p ictl-update fleet`.** Kỳ vọng: FAIL.
- [ ] **Step 3: Cài đặt** theo quy tắc trên.
- [ ] **Step 4: Chạy các lệnh bắt buộc**, cộng `python3 tests/terminal.py --binary target/debug/iphone-control --test-dir target/debug/deps`. Kỳ vọng: PASS.
- [ ] **Step 5: Commit** `feat(cli): instance add/list/remove/check for android instances`

### Task 4: CLI và `setup` theo nền tảng: hỏi nền tảng, bước "Phone" cho Android, từ chối lệnh chỉ có trên iOS, `status` nói Android

**Files:**
- Modify: `apps/iphone-control/src/guide.rs` (`full_with` :166-212, menu `--reconfigure` :109-155, setup cho instance có tên), `apps/iphone-control/src/status.rs`, `apps/iphone-control/src/main.rs` (chặn lệnh theo nền tảng), `apps/iphone-control/src/account.rs` (`passcode`)
- Create: `apps/iphone-control/src/android_setup.rs`
- Test: inline tests trong các file trên

**Interfaces:**
- Consumes:
  - `Platform::from_setting` (Task 1);
  - `ictl_android::agent::{AGENT_VERSION, SERVER_APK_SHA256, TEST_APK_SHA256}`;
  - `ictl_android_daemon` `config::agent_apks` (`config.rs:40-47`; nếu đang private thì đổi thành `pub`, vì crate Android không bị ràng buộc "chỉ thêm").
- Produces:
  - `fn cli_platform() -> Platform`, đọc `ICTL_PLATFORM` của process sau khi `load_into_process` đã chạy.
  - `android_setup::phone(cli) -> anyhow::Result<()>`

Quy tắc:
- **Hỏi nền tảng.** Bước đầu tiên của `full_with` (trước Language) hỏi "Máy này điều khiển: 1) iPhone/iPad 2) Android", mặc định theo giá trị hiện tại. Kết quả ghi bằng `EnvFile::set(PLATFORM, …)`; nếu là `ios` thì xóa khóa đi để file giữ như cũ.
- **Các bước iOS giữ nguyên thứ tự và chữ.**
- **Các bước Android:** Language, Proxy, Background service (khởi động lại), Phone (Android), Notifications, MCP.
  - Không có Apple ID, passcode, Wi-Fi.
  - Menu `--reconfigure` cho Android bỏ các mục Apple ID và Auto-unlock passcode. Menu iOS giữ nguyên.
- **Phone (Android):**
  - Chờ tối đa 60 s cho tới khi `discover` thấy một thiết bị đã cho phép.
  - Thấy thiết bị nhưng chưa cho phép: in câu nhắc bấm "Allow USB debugging".
  - Kiểm tra APK agent ở đường `agent_apks`. Thiếu thì in đường dẫn cần đặt file, hai URL release chính thức `https://github.com/appium/appium-uiautomator2-server/releases/download/v10.6.6/<tên>` và SHA-256 lấy từ hằng số. Không tự tải (phase 4).
- **Từ chối với Android:** khi `cli_platform() == Android`, các lệnh `passcode`, `login`, `sign`, `resign`, `wda-bridge`, `wifi`, `unlock-reset`, `doctor` thoát mã 2 trước khi làm gì.
  - Chữ: tr!("这条命令只用于 iPhone/iPad：{cmd}", "This command is for iPhone/iPad only: {cmd}") + "\n" + tr!("Android 的对应功能会在以后的版本提供。", "Android support for it comes in a later version.").
  - `passcode` không được ghi file nào.
- **`status` với Android:**
  - Dòng thiết bị: `Phone <udid> <model> Android <version>`.
  - Bỏ các dòng WDA/profile/unlock của iOS.
  - Thêm `Agent ready: <yes/no>` lấy từ `snapshot.state == Ready`.
  - Chữ iOS giữ nguyên.

- [ ] **Step 1: Viết test hỏng.**
  - `the_platform_question_writes_android_and_clears_ios`
  - `ios_setup_steps_are_unchanged`: so danh sách tên bước iOS với danh sách hiện tại.
  - `android_setup_has_no_apple_or_passcode_step`
  - `missing_agent_apks_print_the_path_the_urls_and_the_hashes`
  - `ios_only_commands_refuse_on_android_before_doing_anything`: chạy chính binary với `ICTL_PLATFORM=android`, `passcode set` thoát mã 2 và không tạo file.
  - `android_status_says_android_and_no_wda`
  - `ios_status_text_is_unchanged`: dựng một snapshot iOS, so với chuỗi kỳ vọng hiện tại.
- [ ] **Step 2: Chạy `cargo test -p iphone-control`.** Kỳ vọng: FAIL.
- [ ] **Step 3: Cài đặt** theo quy tắc trên. Thêm lệnh mới in-rồi-thoát (nếu có) vào `sigpipe_default_only_for_commands_that_print_and_end` (`main.rs:825`).
- [ ] **Step 4: Chạy các lệnh bắt buộc và `tests/terminal.py`.** Kỳ vọng: PASS.
- [ ] **Step 5: Commit** `feat(cli): setup and status speak android; iOS-only commands refuse on android`

### Task 5: MCP theo nền tảng

**Files:**
- Create: `crates/ictl-mcp/src/android_text.rs` (hướng dẫn và mô tả tool cho Android)
- Modify: `crates/ictl-mcp/src/schema.rs` (thêm `instructions_for`, `tools_for`; hàm cũ giữ nguyên), `crates/ictl-mcp/src/server.rs` (trường `platform`, `initialize` :655, `get_info` :651, `list_tools` :667, `call_tool_inner`), `crates/ictl-mcp/src/lib.rs` (export), `apps/iphone-control/src/main.rs:564-568` (truyền gợi ý nền tảng)
- Test: `crates/ictl-mcp/src/tests.rs`

**Interfaces:**
- Consumes: `ictl_protocol::platform::Platform`, `DaemonSnapshot::platform()` (Task 1); identity của daemon Android (Task 2).
- Produces:
  - `pub fn instructions_for(p: Platform) -> &'static str`. Với `Ios` trả đúng `instructions()`.
  - `pub fn tools_for(p: Platform, dev: bool) -> Vec<Tool>`. Với `Ios` trả đúng `tools_with(dev)`.
  - `pub fn serve_stdio_with(socket, lease, task_token, hint: Option<Platform>)`. Hàm `serve_stdio` cũ gọi nó với `None`.
  - `McpServer` thêm trường riêng `platform: Arc<Mutex<Option<Platform>>>` và `hint: Option<Platform>`.

Quy tắc:
- **Chọn nền tảng.**
  - `initialize` gọi `protocol::snapshot(&socket, Some(3 s))`. Có snapshot thì dùng `snapshot.platform()` và lưu lại.
  - Không có snapshot thì dùng `hint`, tức `ICTL_PLATFORM` của process do `apps` truyền vào. Nếu `hint` cũng không có thì dùng `Ios` nhưng **không lưu**.
  - `list_tools` hỏi lại khi chưa lưu được. Đã lưu thì không hỏi nữa trong session.
  - Không hỏi daemon bên trong `call_tool_inner`, vì các test kịch bản daemon giả có thứ tự cứng (research-3b-mcp §5).
- **`back`/`recents` với iOS.** Nền tảng đã lưu là `Ios` và tool `iphone_press_button` (kể cả bước trong `iphone_batch`) có `button` là `back` hoặc `recents`: trả lỗi trước khi gửi gì.
  - Chữ: tr!("这个按键只在 Android 上有：{b}", "This button exists only on Android: {b}").
  - Nền tảng chưa biết thì cho đi qua; daemon iOS sẽ tự từ chối.
- **`iphone_list_devices`.** Khi nền tảng là `Android`, `structured_content` thêm `"platform": "android"`. Phần text giữ đúng chữ daemon trả. iOS giữ nguyên từng byte.
- **Bộ chữ Android.**
  - Hướng dẫn tiếng Anh, viết đúng như sau:
    > Controls a real Android phone or an Android emulator connected through adb (USB, or an emulator on this computer). Coordinates are in points (dp), the same as the pixels of an iphone_screenshot image. Before acting, look at the screen with iphone_screenshot or iphone_list_elements; prefer iphone_tap_element whenever the target has text. Games, maps and similar screens have no element tree: work from screenshots and coordinates, and zoom into small icons or text with an iphone_screenshot region. Apps are named by package id (e.g. com.android.settings) or by display name. iphone_press_button also takes back and recents. A locked phone without a screen lock is unlocked before an action; with a PIN, pattern or password, ask the user to unlock it. Check the result with a screenshot after each action. Ask the user before anything that pays, deletes, sends a message, or changes account or privacy settings. Save time: action tools accept then=elements or then=screenshot to return the screen once it has settled, without a separate call; send a few predictable steps in a row (keys, menu levels, forms) as one iphone_batch; wait for a page with iphone_wait_for instead of repeated screenshots. With several devices connected only one is controlled at a time: see them with iphone_list_devices, switch with iphone_select_device.

    Bản tiếng Trung dịch theo văn phong của `instructions()`.
  - Mô tả tool: viết lại cho `status`, `screenshot`, `tap`, `swipe`, `long_press`, `type_text`, `press_button` (enum `["home","back","recents","volume_up","volume_down","lock"]`), `list_apps`, `launch_app`, `terminate_app`, `open_url`, `list_devices`, `select_device`, `scroll_collect` (tham số `x`), `batch` (ví dụ).
    - Thay các câu nói về WDA, CoreDevice/HID, iOS 27+, pasteboard, Spotlight, SpringBoard, Safari, bundle ID, iPad và mã khóa bằng hành vi Android: package id, trình duyệt mặc định, `setText`/`input text`, `back`.
    - Tên tool, tên tham số, `required` và annotations giữ nguyên.
  - Dev tools: `web_targets` và `web_eval` không có trong danh sách tool Android. Các dev tool khác nói `.apk` và logcat.

- [ ] **Step 1: Viết test hỏng** (`tests.rs`):
  - `ios_text_is_byte_identical_to_the_old_functions`: cho cả `Lang::En` và `Lang::Zh`, so `instructions_for(Ios)` với `instructions()`, và JSON của `tools_for(Ios, dev)` với `tools_with(dev)` cho `dev` = true và false.
  - `android_text_names_android_and_none_of_the_ios_words`: không chứa `iPhone`, `iPad`, `iOS`, `WDA`, `CoreDevice`, `Safari`, `SpringBoard`, `Spotlight`, `bundle`, ngoại trừ tên tool `iphone_*`. Phải có `Android`, `package`, `back`.
  - `android_tools_keep_names_params_and_annotations`
  - `english_android_definitions_have_no_chinese`
  - `initialize_picks_android_from_the_daemon_s_registry`: daemon giả trả snapshot có `instance.registry=/x/instances-android`.
  - `initialize_without_a_daemon_uses_the_hint_then_ios`
  - `list_tools_asks_again_while_the_platform_is_unknown`
  - `back_on_a_known_ios_daemon_is_refused_before_sending`: daemon giả không nhận request nào.
  - `back_with_an_unknown_platform_is_passed_on`
  - `list_devices_on_android_adds_the_platform_to_structured_content`
- [ ] **Step 2: Chạy `cargo test -p ictl-mcp`.** Kỳ vọng: FAIL.
- [ ] **Step 3: Cài đặt** theo quy tắc trên. `initialize` dựng info bằng `negotiate_initialize` rồi đặt `instructions = instructions_for(p)`.
- [ ] **Step 4: Chạy các lệnh bắt buộc**, cộng `cargo test -p ictl-viewer` và `node tests/viewer/smoke.mjs --binary target/debug/iphone-control` (viewer tạo một `McpServer` cho mỗi session). Kỳ vọng: PASS, test viewer không phải sửa.
- [ ] **Step 5: Commit** `feat(mcp): instructions and tool descriptions follow the daemon's platform`

### Task 6: Tách `dispatch.rs` (chỉ di chuyển code)

**Files:**
- Create: `crates/ictl-android-daemon/src/dispatch/check.rs` (`not_on_android`, `checks_endpoint`, `button_keycode`, `bad_button`, `check_request`, tức `dispatch.rs:662-841`), `crates/ictl-android-daemon/src/dispatch/lock.rs` (`TaskCheck`, `Waiting`, `acquire`, `cancelled`, `preflight_task_check`, `lock_admitted`)
- Modify: `crates/ictl-android-daemon/src/dispatch.rs` (re-export `pub(crate) use check::{…}; pub(crate) use lock::{…};` để mọi caller giữ nguyên đường dẫn)

**Interfaces:**
- Consumes: không có.
- Produces: không đổi gì bên ngoài module.

- [ ] **Step 1: Di chuyển code**, không đổi thân hàm. Link rustdoc trỏ tới item bị di chuyển phải sửa sang đường dẫn mới.
- [ ] **Step 2: Chạy các lệnh bắt buộc.** Kỳ vọng: PASS, số test không đổi, `wc -l crates/ictl-android-daemon/src/dispatch.rs` < 600.
- [ ] **Step 3: Commit** `refactor(android-daemon): move request checks and task locking out of dispatch.rs`

### Task 7: Gõ chữ: `\n` bấm Return (giống iOS), ô mật khẩu không có focus (R34), task log không lưu chữ đã gõ

**Files:**
- Modify: `crates/ictl-android-daemon/src/tools/text.rs` (`type_text` :44, `send_text` :110-131, `type_ascii` :157, `replace_text`), `crates/ictl-android-daemon/src/dispatch.rs:78-84` (`auto_step`)
- Test: `crates/ictl-android-daemon/src/tools/tests/text.rs`, `crates/ictl-android-daemon/src/dispatch/tests.rs`

**Interfaces:**
- Consumes: `FakeDevice` ops `set_text`, `key`, `input_text_ascii`, `tree` (3a).
- Produces: `fn logged_request(req: &Request) -> Cow<'_, Request>`. Với `TypeText`/`ReplaceText`, `text` được thay bằng `"••••••"`.

Quy tắc `\n`. iOS coi `\n` là Return (`ictl-daemon/src/tools/input/text.rs:60,135,399`).
- Tách `text` theo `'\n'`. Kiểm tra mọi phần trước khi gửi bất cứ gì:
  - Phần nào đi đường `input text` mà không phải ASCII thì từ chối toàn bộ (Preflight, `NotSent`).
  - Ô mật khẩu mà có `\n` thì từ chối toàn bộ, với chữ: tr!("密码框里不能用 \\n，回车请用 submit", "No \\n in a password field; use submit to press Return").
- Gửi theo thứ tự. Mỗi phần khác rỗng đi qua `send_text` như hiện nay. Giữa hai phần, và cho `\n` ở cuối, bấm `ENTER` (66). Mỗi đơn vị gửi đúng một lần.
- Một đơn vị lỗi thì dừng ngay.
  - Đơn vị đầu lỗi: giữ nguyên `Delivery` của nó.
  - Từ đơn vị thứ hai trở đi: `Failure::action(Delivery::Sent, FailureStage::Send, …)`, với chữ tr!("已输入 {k} 段、按了 {j} 次回车，其余没有发送；请截图确认，不要重复", "Typed {k} part(s) and pressed Return {j} time(s); the rest was not sent. Check with a screenshot and don't repeat").
- `submit=true` cộng với `\n` ở cuối thì bấm Return hai lần, như iOS.
- `replace_text` có `\n`: ghi bằng `setText` như cũ. Đọc lại so theo `bare()`, nên ô một dòng cho kết quả `Unknown` kèm ghi chú, không báo lệch.

Quy tắc R34. Không có ô nào focus nhưng bàn phím đang hiện:
- Đọc cây một lần trước khi đi đường `input text`.
- Có `SecureTextField` đang hiện thì từ chối (Preflight, `NotSent`), với chữ: tr!("屏幕上有密码框但没有获得焦点；先点一下它再输入", "A password field is on screen but has no focus; tap it first, then type").
- Đọc cây lỗi thì đi tiếp như hiện nay.

Quy tắc task log:
- `auto_step` nhận `logged_request(&req)`.
- Bước do MCP thông báo không đổi. #400 vẫn chạy ở MCP.

- [ ] **Step 1: Viết test hỏng.**
  - `newline_in_text_presses_enter_between_parts`: ops theo thứ tự `set_text a`, `key 66`, `set_text b`.
  - `trailing_newline_presses_return`
  - `submit_and_a_trailing_newline_press_return_twice`
  - `a_failed_part_stops_the_rest_and_is_never_resent`: phần 2 lỗi. Kỳ vọng `Delivery::Sent`, sau lỗi không còn op nào, và không có op nào lặp lại.
  - `newline_in_a_password_is_refused_before_anything_is_sent`
  - `a_non_ascii_later_part_on_the_input_text_path_refuses_everything_first`
  - `replace_with_newline_in_a_single_line_field_is_unverified_not_a_mismatch`
  - `no_focused_field_with_a_password_field_on_screen_refuses_input_text`
  - `no_focused_field_and_no_password_on_screen_still_types_through_input_text` (R23 vẫn giữ)
  - `tree_unreadable_goes_ahead_with_input_text`
  - `auto_step_does_not_log_typed_text`: event của task không chứa `s3cret`.
  - `replace_text_is_masked_too`
  - `announced_steps_are_unaffected`
- [ ] **Step 2: Chạy `cargo test -p ictl-android-daemon text`.** Kỳ vọng: FAIL.
- [ ] **Step 3: Cài đặt** theo quy tắc trên.
- [ ] **Step 4: Chạy các lệnh bắt buộc.** Kỳ vọng: PASS.
- [ ] **Step 5: Commit** `fix(android-daemon): newline presses Return, an unfocused password field blocks input text, task logs hide typed text`

### Task 8: Scope của task: link mở bằng app nào (R16), hộp thoại xin quyền, trạng thái khóa không chắc

**Files:**
- Modify: `crates/ictl-android-daemon/src/scope.rs` (`scope_gate` :83-103, `front_app` :125-143, `scope_recheck` :145-160), `crates/ictl-android-daemon/src/tools/apps.rs` (thêm `url_handler`), `crates/ictl-android-daemon/src/tools/alert.rs:20-39` (tách hàm dùng chung), `crates/ictl-android-daemon/src/unlock.rs:43-60`
- Test: `crates/ictl-android-daemon/src/dispatch/tests.rs`, `crates/ictl-android-daemon/src/tools/tests/` (file unlock/observe hiện có)

**Interfaces:**
- Produces:
  - `pub(crate) async fn url_handler(g: &…, url: &str) -> Option<String>`. Chạy `cmd package resolve-activity --brief -a android.intent.action.VIEW -d <url đã quote>` và đọc dòng `pkg/Activity` cuối cùng. Kết quả là `android/com.android.internal.app.ResolverActivity`, lỗi, hoặc không có dòng nào thì trả `None`.
  - `pub(crate) fn system_dialog_up(profile, owner: &str, tree: &Node) -> bool`, dùng chung cho `alert_check` và `front_app`.

Quy tắc:
- **R16.** `Check::Url(u)` khi task có scope:
  - `url_handler` trả `Some(pkg)` thì đi như `Target::Launch(pkg)`. App trong scope thì không hỏi; app ngoài scope thì hỏi về `pkg`, và đồng ý thì thêm `pkg` vào scope.
  - `None` thì `Target::AlwaysWhenScoped` với action tr!("打开链接", "Open a link") và detail gồm URL cùng câu tr!("不知道会由哪个 App 打开", "Which app opens it isn't known").
  - Không bao giờ hiện chữ "Safari" và không bao giờ thêm `com.apple.mobilesafari`.
- **Hộp thoại xin quyền.** Giống iOS: alert của SpringBoard luôn nằm trong scope.
  - Trong `front_app`: owner nằm trong `dialog_packages` của profile OEM, và cây có `alert()`, thì trả `SYSTEM_UI`.
  - Owner là permissioncontroller nhưng cây không có `Alert` (trang Settings › Permissions) thì vẫn ngoài scope.
  - Đọc cây lỗi thì trả owner. Kết quả là ngoài scope, tức sẽ hỏi.
- **Khóa không chắc** (minor 3 của final review 3a):
  - `lock_state` trả `Uncertain` khi cache đã hết hạn: làm đúng một lượt `WAKEUP` + `wm dismiss-keyguard` + đọc lại.
  - Vẫn `Uncertain` thì từ chối hành động (Preflight, `NotSent`), với chữ giống câu "khóa có mã" hiện có ở `unlock.rs`.

- [ ] **Step 1: Viết test hỏng.**
  - `url_in_a_scoped_task_asks_about_the_app_that_opens_it`: câu hỏi chứa `com.android.chrome`, không chứa `Safari`.
  - `url_opened_by_an_app_in_scope_is_not_asked`
  - `url_with_no_handler_or_a_chooser_always_asks_in_a_scoped_task`
  - `approving_a_url_adds_the_handler_not_safari`
  - `url_in_an_unscoped_task_is_not_asked`
  - `permission_dialog_in_front_is_in_scope_of_a_scoped_task`
  - `permissions_settings_page_is_still_out_of_scope`
  - `dialog_tree_unreadable_asks_as_before`
  - `recheck_accepts_a_permission_dialog_that_appeared_after_the_gate`
  - `uncertain_lock_read_is_checked_again_before_a_tap`
  - `uncertain_twice_is_refused_preflight`
- [ ] **Step 2: Chạy `cargo test -p ictl-android-daemon`.** Kỳ vọng: FAIL ở các test mới.
- [ ] **Step 3: Cài đặt** theo quy tắc trên.
- [ ] **Step 4: Chạy các lệnh bắt buộc.** Kỳ vọng: PASS.
- [ ] **Step 5: Commit** `fix(android-daemon): links are scoped by the app that opens them; permission dialogs are in scope; an uncertain lock is checked again`

### Task 9: Gọi thiết bị theo transport id

**Files:**
- Modify: `crates/ictl-android/src/adb/mod.rs:78-84` (`Adb::open`), `crates/ictl-android/src/adb/{shell.rs,sync.rs}`, `crates/ictl-android/src/surface.rs` (`AndroidSurface`), `crates/ictl-android/src/u2.rs` (`U2Client`), `crates/ictl-android/src/agent.rs`, `crates/ictl-android-daemon/src/supervise.rs` (`Conn` :177-183, `bring_up` :427-456), `crates/ictl-android-daemon/src/tools/apps.rs` (`Remote::Adb` :365-449), `crates/ictl-android-daemon/src/fake_adb.rs:241`
- Test: `crates/ictl-android/src/adb/tests.rs`, test của daemon

**Interfaces:**
- Produces:
  - `pub enum AdbTarget { Serial(String), Transport { id: u64, serial: String } }`.
  - `AdbTarget::service_prefix(&self) -> String` trả `host:transport-id:{id}` hoặc `host:transport:{serial}`.
  - `AdbTarget::serial(&self) -> &str`, chỉ dùng để hiển thị.
  - `impl From<&str> for AdbTarget`.
  - `Adb::open(&self, target: &AdbTarget, service)`. Các method khác nhận `impl Into<AdbTarget>`, hoặc `&AdbTarget` nếu chữ ký cần.
  - `AndroidSurface::connect(adb, target: AdbTarget)`.

Quy tắc:
- Endpoint có `transport_id` thì mọi kết nối của surface, agent, `Remote` và `supervise` dùng `Transport`. Không có thì dùng `Serial`, như cũ.
- Transport id cũ thì adb trả `FAIL`. Lỗi này thành `NotSent` với chữ "device not found" hiện có. Không bao giờ thử lại bằng serial.

- [ ] **Step 1: Viết test hỏng.**
  - `open_by_transport_id_sends_host_transport_id`
  - `open_without_a_transport_id_uses_the_serial`
  - `stale_transport_id_is_refused_not_sent_to_the_reused_serial`: fake adb liệt kê lại `emulator-5554` với transport 3, sau khi surface đã mở trên 2.
  - `agent_start_addresses_the_device_by_transport_id`
  - `remote_install_uses_the_transport_id`
- [ ] **Step 2: Chạy `cargo test -p ictl-android -p ictl-android-daemon`.** Kỳ vọng: FAIL.
- [ ] **Step 3: Cài đặt.** Fake adb thêm nhánh `host:transport-id:<n>`.
- [ ] **Step 4: Chạy các lệnh bắt buộc**, cộng gate emulator `cargo test -p ictl-android-daemon --test emulator -- --ignored --test-threads=1` trên emulator cục bộ (proxy adb như CONTRIBUTING). Kỳ vọng: 4/4 PASS.
- [ ] **Step 5: Commit** `fix(android): address the device by its transport id when adb gives one`

### Task 10: `tests/device --platform android`

**Files:**
- Modify: `tests/device/device.py`, `tests/device/run.py`, `tests/device/scenarios.py`, `tests/device/tasks.py`, `tests/device/instances.py`, `tests/device/compare.py`, `crates/ictl-android/src/tree.rs:337-345` (nếu bước thăm dò cần)
- Create: `tests/device/fetch_agent_apks.py` (stdlib; đọc `AGENT_VERSION` và hai SHA-256 từ `crates/ictl-android/src/agent.rs` bằng regex, tải bằng `urllib` về thư mục được chỉ định, kiểm SHA, sai thì exit 1), `tests/device/test_android.py`
- Test: `tests/device/test_android.py` (stdlib, chạy trong CI hiện có)

**Interfaces:**
- Consumes: chữ trả về của daemon Android (`tools/mod.rs:96`, `devices.rs:158-166`, `apps.rs:84-88`).
- Produces:
  - `device.PLATFORMS: dict[str, Platform]`, trong đó `Platform` là dataclass với các trường `name`, `clock`, `settings`, `browser`, `home: tuple[str, ...]`, `search_kind`, `unavailable: tuple[str, ...]`.
    - iOS: `com.apple.mobiletimer`, `com.apple.Preferences`, `com.apple.mobilesafari`, `(SPRINGBOARD,)`, `"SearchField"`, chữ `UNAVAILABLE` hiện có.
    - Android: `com.google.android.deskclock`, `com.android.settings`, `com.android.chrome`, `("com.google.android.apps.nexuslauncher", "com.android.launcher3")`, `"TextField"`, cùng chữ "UiAutomator2 agent" của `core.rs:472-481`.
  - `device.platform_from(argv_value: str|None, env) -> Platform`. Cờ `--platform` thắng; sau đó tới `ICTL_PLATFORM`; mặc định là `ios`.
  - `Device.line()` cho Android: `"{model}, Android {ver}, {w}x{h} pt, agent, {udid}"`. Dòng iOS giữ nguyên.
  - `controlled()` đọc được dòng `Name (model Android 16, emulator:ictl-ci)` và dòng serial thật.

Quy tắc:
- **Thăm dò trước** (Step 1). Trên emulator cục bộ, chạy `list_elements` ở tab bar của Clock.
  - Tab đang chọn mà không có `value="1"`: sửa `tree.rs` sao cho node không `checkable` nhưng `selected` có `value = "1"`, còn lại giữ như cũ. Thêm test `a_selected_tab_reads_as_value_one` trong `crates/ictl-android/src/tree/tests` (hoặc file test tree hiện có). Fixture lấy từ dump thật, đã lọc dữ liệu cá nhân.
  - Ghi kết quả thăm dò vào report.
- **`run.py --platform android`**, các bước mặc định:
  - Không tìm thấy (`MISSING`), Home.
  - Mở Clock, đổi tab bằng `then=elements`, quay lại tab cũ.
  - Chụp toàn màn hình, chụp một dải có phóng to.
  - Home, mở Settings, chạm phần tử có label hoặc id chứa `search` (không phân biệt hoa thường), gõ `wifi`, `list_elements filter=TextField` đọc lại đúng `wifi`, `wait_for wifi`.
  - Home, `status` có package launcher.
  - Không dùng chữ tiếng Anh của UI để khẳng định gì, trừ `search`.
- **`scenarios.py --platform android`.**
  - Chạy được: `tools`, `typing` (#32, #143 với ô tìm kiếm Settings), `editing` (#159, #160, #161), `delivery`, `collect`, `fresh`, `batch` (kiểm Home bằng `home` của platform, không dùng `"Icon "`).
  - `url` và `lock` chỉ chạy khi bật. `lock` chỉ dành cho máy không đặt mã.
  - Có trong danh sách nhưng in `SKIP (iOS only)`: `idle`, `menu`, `remote`, `restart`, cùng các nhánh `p.d.native`/WDA.
  - Ngưỡng thời gian cứng dùng giá trị theo platform. Android: long press < 10 s, `wait_for` bỏ cuộc trong khoảng 1.5–10 s.
- **`tasks.py --platform android`:** `run` và `scope` dùng package của platform. `scope` kiểm câu hỏi về link nêu `com.android.chrome` (Task 8) thay cho Safari. `self`, `remote` và `restart` bị SKIP khi không có `ICTL_VIEWER`.
- **`compare.py --targets android`** in `OVER`/`OK` cho các ngưỡng spec 8 (tap+then=elements ≤ 1.5 s, screenshot ≤ 0.8 s, list_elements ≤ 1.0 s). Mặc định exit 0; `--strict` thì exit 1.
- **`instances.py`** truyền `--platform` cho script con.

- [ ] **Step 1: Thăm dò** trên emulator cục bộ theo quy tắc trên. Viết test cho `tree.rs` nếu cần, rồi chạy `cargo test -p ictl-android`.
- [ ] **Step 2: Viết test hỏng** (`test_android.py`):
  - `test_android_device_line_parses`
  - `test_android_serial_line_parses`
  - `test_platform_flag_beats_env`
  - `test_android_line_says_android_and_agent`
  - `test_android_unavailable_matches_the_agent_text`
  - `test_ios_constants_are_unchanged`
  - `test_compare_targets_flag_over_and_ok`
  - `test_fetch_reads_version_and_hashes_from_agent_rs`
- [ ] **Step 3: Chạy `python3 -m unittest discover -s tests/device -p 'test_*.py'`.** Kỳ vọng: FAIL ở các test mới, test cũ PASS.
- [ ] **Step 4: Cài đặt.** Chạy trên emulator cục bộ:
  - `scenarios.py --platform android` (daemon Android có socket riêng).
  - `tasks.py --platform android` với `ICTL_BIN`/`ICTL_SOCKET` riêng.
  - `run.py --platform android` ×3.

  Kỳ vọng: mọi scenario áp dụng được đều PASS. Lưu output vào scratchpad, không commit.
- [ ] **Step 5: Commit** `test(device): run.py, scenarios.py and tasks.py take --platform android`

### Task 11: Job CI emulator và tài liệu

**Files:**
- Create: `tests/device/android_ci.sh`. Chạy từ gốc repo:
  1. Tải APK (`fetch_agent_apks.py`).
  2. Build `target/debug/iphone-control` nếu chưa có.
  3. Khởi động daemon `ICTL_PLATFORM=android IPHONE_UDID=emulator:ictl-ci IPHONE_CONTROL_LANG=en`, với `--socket`/`--data-dir` trong `$RUNNER_TEMP` hoặc `mktemp -d`.
  4. Chờ `status` báo Ready, tối đa 180 s.
  5. Chạy `scenarios.py --platform android` rồi `tasks.py --platform android`.
  6. Lưu `shots/` và log vào `$ARTIFACT_DIR`.
  7. `trap` dừng daemon theo PID.
- Modify: `.github/workflows/ci.yml`, `CONTRIBUTING.md`, `.github/PULL_REQUEST_TEMPLATE.md`, `docs/dev/regression-cases.md`, `docs/decisions.md`, `CHANGELOG.md`, `CHANGELOG.zh-CN.md`, `THIRD_PARTY.md` (hoặc file license hiện có ghi WebDriverAgent), `website/guide/*.md` và `website/en/guide/*.md` (chỗ nói về instance và cách cài)

Quy tắc CI:
- **Job `changes`:** thêm bước `dorny/paths-filter@v4` thứ hai, quantifier mặc định, output `android`. Các path:
  - `crates/ictl-android/**`, `crates/ictl-android-daemon/**`, `crates/ictl-behavior/**`, `crates/ictl-ui/**`, `crates/ictl-mcp/**`, `crates/ictl-protocol/**`
  - `apps/iphone-control/**`, `tests/device/**`, `Cargo.lock`, `.github/workflows/ci.yml`
- **Job `android-emulator`:**
  - `needs: [changes]`.
  - `if: ${{ !cancelled() && (github.event_name != 'pull_request' || needs.changes.outputs.android == 'true') }}`.
  - `runs-on: ubuntu-latest`, `timeout-minutes: 45`.
  - Các bước:
    1. Checkout.
    2. Bật KVM bằng luật udev.
    3. `dtolnay/rust-toolchain@1.99.1`.
    4. `Swatinem/rust-cache@v2` (`key: android-emulator`).
    5. `cargo build --locked -p iphone-control`.
    6. venv + `pip install -r tests/device/requirements.txt`.
    7. `actions/cache@v5` cho `~/.android/avd/*` và `~/.android/adb*` (key `avd-${{ matrix.api }}-x86_64-google_apis`), cộng thư mục APK (key theo `AGENT_VERSION`).
    8. `reactivecircus/android-emulator-runner@v2` với `api-level: ${{ matrix.api }}`, `target: google_apis`, `arch: x86_64`, `avd-name: ictl-ci`, `disable-animations: true`, `emulator-options: -no-window -gpu swiftshader_indirect -noaudio -no-boot-anim -no-snapshot-save`, `script: bash tests/device/android_ci.sh`.
    9. `actions/upload-artifact@v7` với `if: always()`.
  - Matrix `api`: `[34]` cho push và PR; `[30]` cho `schedule` (cron `17 3 * * *`) và `workflow_dispatch` (input `api`).
- **Không bắt buộc** trong ruleset lúc đầu, giống `macos`. Ghi vào CONTRIBUTING rằng PR có đụng các path ở trên phải thấy job này xanh. Ghi chú: trên fork, lịch chạy phải được bật trong tab Actions.

Quy tắc tài liệu:
- **`docs/decisions.md`:** thêm D31 cho 3b. Viết theo văn phong D30: tiếng Trung, có lý do và cái giá. Gồm:
  - Tín hiệu nền tảng là `instance.registry`.
  - `resolve` đặt `ICTL_PLATFORM` cho instance có tên.
  - Thứ tự chọn chữ MCP.
  - `back`/`recents` bị từ chối với iOS.
  - Hộp thoại xin quyền nằm trong scope.
  - `\n` = Return.
  - Task log Android che chữ đã gõ.
  - Job CI chưa bắt buộc.
- **`docs/dev/regression-cases.md`:** thêm dòng `[Android]` #366 trở đi, cho các ca: `\n`, mật khẩu không có focus, link theo app, hộp thoại xin quyền, transport id, instance trùng tên, chữ MCP theo nền tảng. Mỗi dòng nêu tên test có thật. Sửa đoạn đầu file để nói `[Android]` và `--platform`.
- **`CONTRIBUTING.md`:**
  - Thêm "Testing on an Android emulator": `--platform android`, `fetch_agent_apks.py`, `android_ci.sh`.
  - Required tests 2 và 4 nói thay đổi nào cần thiết bị nào.
  - Thêm `android-emulator` vào danh sách check.
  - Vòng `cargo fmt` ở dòng 36 khớp với `ci.yml`.
- **PR template:** trường thiết bị cho Android là model/AVD, API level, host.
- **CHANGELOG** (`[Unreleased]` › New, cả hai file): một dòng cho mỗi ý:
  - Instance Android và `setup`.
  - MCP nói Android.
  - Script test `--platform android`.
  - Job CI emulator.
- **THIRD_PARTY:** `appium-uiautomator2-server` v10.6.6, Apache-2.0, tải lúc chạy, không đóng gói.

- [ ] **Step 1: Viết `android_ci.sh`** và chạy cục bộ trên emulator (qua proxy adb như CONTRIBUTING; tên AVD cục bộ đặt qua biến `ICTL_CI_AVD`, mặc định `ictl-ci`). Kỳ vọng: script exit 0, có artifact.
- [ ] **Step 2: Sửa `ci.yml`** và kiểm cú pháp: `python3 -c "import yaml,sys; yaml.safe_load(open('.github/workflows/ci.yml'))"` hoặc `actionlint` nếu có. Kỳ vọng: không lỗi.
- [ ] **Step 3: Viết tài liệu**, rồi chạy `python3 tests/check_regression_cases.py` và lint tài liệu của repo (`cargo test -p ictl-protocol the_code_uses_the_names_from_here`). Kỳ vọng: PASS.
- [ ] **Step 4: Commit** `ci: run the android scenarios on an emulator; docs for android instances and tests`

### Task 12: Kiểm tra cuối (controller làm, không phải subagent)

- [ ] **Step 1: Gate emulator** trên HEAD. Chạy `cargo test -p ictl-android-daemon --test emulator -- --ignored --test-threads=1` (4/4), `tests/device/android_ci.sh`, và `run.py --platform android` ×5 kèm `compare.py --targets android`. Ghi lại số đo.
- [ ] **Step 2: Required tests trên iPhone** (người dùng cắm máy):
  - `run.py` ×5 và `scenarios.py` trên bản release đang cài và trên HEAD.
  - `compare.py` (bước cố định tab như lần 3a).
  - Thêm một lượt MCP: chữ `initialize` của iOS giống bản `main` từng byte.
- [ ] **Step 3: Đo lại trên Pixel** (chỉ khi người dùng cho phép và cắm máy): `run.py --platform android` ×5 với `compare.py --targets android`. Ghi số đo vào D31. Không cài hay đổi gì khác trên máy.
- [ ] **Step 4: Trả lại trạng thái máy:** brew service chạy, chọn thiết bị `auto`.
- [ ] **Step 5:** Hỏi người dùng trước khi push và mở PR lên `antran-qe/iphone-control`.
