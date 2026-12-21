# Android support — Giai đoạn 3a (daemon Android trên emulator) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Dựng crate `ictl-android-daemon`. Lệnh `ICTL_PLATFORM=android iphone-control daemon` chạy daemon này, và nó trả lời đủ các `Request` của 18 tool MCP trên emulator, với cùng chữ trả về, `Delivery`/`FailureStage` và cơ chế điều khiển task như daemon iOS, mà **không sửa một dòng** code iOS.

**Architecture:** Spec mục 5.1, 5.3–5.12 (bỏ phần phase 4) và 6.
- Daemon nói đúng protocol của `ictl-protocol`: Unix socket 0600, mỗi dòng một JSON. Nhờ vậy `ictl-mcp`, CLI và `ictl-tasks` dùng được như hiện tại, không phải đổi gì.
- `then=`, `batch`, kiểm tra alert sau hành động và che chữ bí mật (#400) chạy trong MCP, không thuộc phạm vi daemon.
- Tool đi qua một trait `AndroidOps: Surface`. Trait này nằm trong `ictl-android`; `AndroidSurface` cài thật, còn bản giả (feature `fake`) dùng cho unit test của daemon.
- Vòng lặp chung lấy từ `ictl_behavior::run`. Máy trạng thái, lease, registry và dispatch là bản riêng của Android. Bản iOS (`ictl-daemon`) chỉ dùng để đọc làm mẫu.

**Tech Stack:** Rust (workspace hiện có, khóa phiên bản theo D9). Chỉ dùng dependency đã có trong workspace: `tokio`, `serde`, `serde_json`, `anyhow`, `thiserror`, `tracing`, `uuid`, `libc`, `base64`. Agent là `appium-uiautomator2-server` v10.6.6.

**Spec:** `docs/superpowers/specs/2026-12-19-android-support-design.md`. Kết quả phase 2: `crates/ictl-android`, `crates/ictl-behavior/src/run`. Phase 2 còn để lại một danh sách việc (carry): `.superpowers/sdd/2026-12-20-android-phase2/progress.md` trong checkout chính, cùng thư mục có `final-review-findings.md`. Những mục cần làm ở phase 3 đã được đưa vào từng task bên dưới.

**Branch:** `feat/ictl-android-daemon`, tách từ `main` (`5e2d89c`). Worktree `../iphone-control-android-daemon`.

**Phạm vi.** Giai đoạn 3 của spec chia thành hai plan.
- **3a (plan này):** daemon và 18 tool trên emulator. Chạy bằng instance mặc định có `ICTL_PLATFORM=android`, hoặc trỏ thẳng bằng `--socket`/`--data-dir`.
- **3b (plan sau):** MCP theo nền tảng (hướng dẫn, mô tả tool, chặn `back`/`recents` với iOS, `platform` trong `list_devices`), `instance add --platform` và registry `instances-android/` cho lúc resolve `--instance`, `setup`, `tests/device/*.py --platform android`, `tasks.py` cho cả hai nền tảng, và job CI emulator.
- **Để phase 4** (theo spec mục 8): mở khóa bằng mã, `doctor`, Wi-Fi, thông báo, đóng gói APK agent trong bản release.

## Global Constraints

- **Đường dẫn iOS không đổi** (spec 5.0): `crates/ictl-daemon`, `crates/ictl-device`, `crates/ictl-wda`, `crates/ictl-ax`, `crates/ictl-sign`, `crates/ictl-unlock`, `crates/ictl-webinspector`, `crates/ictl-video`. Mỗi task kết thúc bằng `git diff --quiet main -- <các đường dẫn đó>` (exit 0).
- **Crate dùng chung chỉ được thêm, và trong plan này chỉ được đụng đúng các chỗ sau:**
  - `crates/ictl-protocol/src/env.rs`: thêm hằng số và mục trong `ALL`.
  - `website/guide/configuration.md`, `website/en/guide/configuration.md`, `packaging/env.example`: thêm dòng, theo yêu cầu của lint tài liệu.
  - `apps/iphone-control/src/main.rs`: nhánh `Command::Daemon`.
  - `apps/iphone-control/Cargo.toml`: thêm một dependency.

  Không đụng `ictl-mcp`, `ictl-tasks`, `ictl-types`, `ictl-ui`, `ictl-viewer`, `ictl-update`. Không thêm biến thể vào `Request`, `Response`, `Link`, `DeviceState`, và không thêm trường vào `DeviceInfo`, `StatusData`, `DaemonSnapshot`, `ListedDevice`: daemon iOS và viewer `match` hoặc dựng các kiểu này đầy đủ.
- Vì có đụng `ictl-protocol` và `apps/`, PR này phải qua Required tests trên iPhone (`CONTRIBUTING.md`, "Required tests"). Người dùng tự chạy, vì cần máy iOS.
- `Cargo.lock` chỉ được **thêm** mục `ictl-android-daemon` và các cạnh tới nó. Crate mới dùng các trường workspace (`version.workspace = true` và các trường khác) như `crates/ictl-android/Cargo.toml`. Thêm crate vào `members`, vào `[workspace.dependencies]`, và vào vòng `cargo fmt` ở `.github/workflows/ci.yml:72`.
- Lệnh bắt buộc trước mỗi commit Rust:
  - `cargo fmt -p ictl-android -p ictl-behavior -p ictl-android-daemon -p iphone-control -- --check`
  - `cargo clippy --workspace --all-targets --all-features --locked -- -D warnings`
  - `cargo test --workspace --all-features --locked`
  - `RUSTDOCFLAGS="-D warnings" cargo doc -p ictl-android -p ictl-behavior -p ictl-android-daemon --no-deps --all-features`
  - `python3 tests/check_behavior_sync.py --strict`
  - `git diff --quiet main -- <đường dẫn iOS>`
- **Chuỗi trả về.** Chuỗi hiển thị viết song ngữ bằng `ictl_l10n::tr!`/`trf!` (D12), tiếng Trung trước, tiếng Anh sau.
  - Chữ trả về của tool phải **giống từng ký tự** với daemon iOS khi ngữ nghĩa giống nhau. Chép nguyên văn từ file:dòng của iOS mà task chỉ ra, và test khóa lại chữ tiếng Anh.
  - Chỗ nào iOS nói "iPhone/WDA" mà Android khác, viết chữ mới. Câu mới giữ đúng cấu trúc câu iOS, chỉ thay danh từ.
- **Không gửi lại input:** input đã `Sent` hoặc `Unknown` mà lỗi thì không gửi lại, kể cả qua đường khác (`input text`, `input keyevent`). Lỗi trả ra mang đúng `Delivery`/`FailureStage` đã có (spec 5.4).
- **Tọa độ:** mọi tọa độ trong protocol tính theo dp và theo hướng xoay hiện tại. Quy đổi bằng `ictl_android::display` (R7: làm tròn bằng `f64::round`, rotation không đọc được thì báo lỗi, không bao giờ coi là 0).
- **Id thiết bị:** `ictl_android::identity::DeviceId`. Máy thật là `ro.serialno`. Emulator là `emulator:<ro.boot.qemu.avd_name>`. Serial `emulator-5554` không bao giờ dùng làm id. Biến chọn thiết bị vẫn là `IPHONE_UDID` (spec 5.1), giá trị là `DeviceId` dạng chuỗi.
- **Biến môi trường:**
  - Tên mới phải khai báo trong `ictl_protocol::env` và dùng qua hằng số. Lint `the_code_uses_the_names_from_here` cấm viết chuỗi literal ngoài `ictl-protocol/src/env.rs` và các thư mục `/tests/`.
  - Thư viện `ictl-android/src` không đọc biến môi trường (R9). Chỉ crate daemon đọc.
- **Agent:**
  - `appium-uiautomator2-server` v10.6.6, cổng 6790 trên máy, SHA-256 như `ictl_android::agent`.
  - Agent sống = `/status` sẵn sàng **và** đọc được cây trong 5 s.
  - Sau mỗi lần start agent phải gọi `new_session()` trước lần `alive()` đầu tiên (carry C7). Nếu không, `alive()` báo chết với một agent khỏe, và daemon restart mãi.
- **Fixture không chứa dữ liệu cá nhân:** không có tên tài khoản, email, số điện thoại, tên Wi-Fi, serial thật hay IP LAN. Placeholder là `0A1B2C3D4E5F` / `192.0.2.10`. Lệnh sau phải in ra rỗng: `git grep -nE "[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[a-z]{2,}" -- crates/ictl-android*/tests/fixtures`.
- **Không thao tác cấm trên thiết bị:** không `locksettings`, không đổi mã khóa, tài khoản, Wi-Fi hay tùy chọn nhà phát triển, không gõ vào màn hình lạ. Test trên thiết bị chạy trên emulator (`ICTL_ANDROID_SERIAL=emulator-5554`).
- Commit bằng git identity của người dùng. Không thêm `Co-Authored-By` hay dòng ghi AI. Message dạng `type(scope): mô tả`.

## Review Focus

1. **Input gửi lại qua đường dự phòng.** Ví dụ `set_text` qua agent lỗi `Sent`, rồi daemon lại gõ bằng `input text`. Kết quả là chữ bị gõ hai lần. → Test ở Task D9 `sent_set_text_is_not_retyped`.
2. **Thao tác nhầm thiết bị.** `IPHONE_UDID` ghim một emulator, emulator đổi cổng, hoặc hai emulator chạy cùng một AVD, hoặc một instance khác đang giữ lease. Kỳ vọng: không bao giờ gửi input vào máy khác, trạng thái là `ClaimedElsewhere` hoặc `Absent`. → Test ở Task D3 và D4.
3. **Agent chết hoặc thành zombie giữa chừng.**
   - Tool trả lỗi rõ ràng và đúng `Delivery`.
   - Supervisor restart agent có backoff.
   - Agent khỏe không bị restart lặp vô hạn (carry C7).

   → Test ở Task D5.
4. **Lách được cơ chế điều khiển task.** Trong lúc một task đang chạy, một lời gọi không có token vẫn chạm được vào máy, hoặc chạm vào app ngoài scope mà không ai được hỏi. → Test ở Task D6.
5. **Màn hình khóa có mã.** Tool chạm hay gõ vào màn hình khóa. Kỳ vọng: lỗi `NotSent`/`Preflight` trước khi gửi bất cứ gì, kèm lời bảo người dùng mở khóa. → Test ở Task D8.

---

### Task D1: Các thao tác Android còn thiếu trong `ictl-android` (trait `AndroidOps` và bản giả)

**Files:**
- Create: `crates/ictl-android/src/ops.rs`, `crates/ictl-android/src/fake.rs` (feature `fake`, giống `ictl-behavior`)
- Modify:
  - `crates/ictl-android/src/u2.rs`: thêm các lời gọi agent.
  - `crates/ictl-android/src/surface.rs`: cài `AndroidOps`; thêm guard xoay 90↔270; `read_ime` phải kiểm tra exit code.
  - `crates/ictl-android/src/identity.rs`: test giá trị vàng cho `lease_file_name`.
  - `crates/ictl-android/Cargo.toml`: feature `fake = ["ictl-behavior/fake"]`.
- Test: `crates/ictl-android/src/u2/tests.rs`, `crates/ictl-android/src/surface/tests.rs`, `crates/ictl-android/tests/agent_on_device.rs` (`#[ignore]`)

**Interfaces:**
- Consumes: `U2Client`, `AndroidSurface`, `ictl_behavior::{Surface, Failure}`, `ictl_behavior::fake::FakeSurface`.
- Produces:
  - `pub struct FocusedField { pub id: String, pub kind: String, pub text: String }`. `kind` dùng từ vựng iOS (`TextField`, `SecureTextField`, …) theo `tree::kind`, đọc từ thuộc tính `className` và `password` của element.
  - `pub struct ShellOutput` (đã có, re-export từ `ops`).
  - `pub trait AndroidOps: Surface + Send`. Mọi hàm trả `impl Future<Output = Result<_, Failure>> + Send`:
    - `long_press(&mut self, at: (f64, f64), secs: f64) -> ()`
    - `tap_count(&mut self, at: (f64, f64), count: u32) -> ()`: một chuỗi W3C actions duy nhất. Các cặp down/up cách nhau `MULTI_TAP_GAP_MS = 80`.
    - `key(&mut self, keycode: u32) -> ()`
    - `focused_field(&mut self) -> Option<FocusedField>`
    - `set_text(&mut self, field_id: &str, text: &str, replace: bool) -> ()`
    - `input_text_ascii(&mut self, text: &str) -> ()`: `input text` qua shell. Từ chối trước khi gửi (`Failure::preflight`) nếu có ký tự ngoài ASCII in được.
    - `ime_shown(&mut self) -> bool`: `dumpsys input_method`, dòng `mInputShown=true`.
    - `shell(&mut self, cmd: &str, timeout: Duration) -> ShellOutput`
    - `install(&mut self, apk: &Path) -> ()`
    - `geometry(&self) -> ictl_types::DisplayGeometry`: hàm thường, không async. Trả geometry của lần đọc gần nhất.
    - `device_props(&self) -> &BTreeMap<String, String>`: hàm thường, không async.
  - Các lời gọi `U2Client` mới:
    - `find_focused() -> Result<Option<String>, U2Error>`: `POST /session/{id}/element` với `{"strategy":"-android uiautomator","selector":"new UiSelector().focused(true)"}`. `no such element` → `None`.
    - `element_attr(id, name) -> Result<String, U2Error>`: `GET …/element/{id}/attribute/{name}`.
    - `element_text(id)`: `GET …/element/{id}/text`.
    - `set_value(id, text, replace: bool)`: `POST …/element/{id}/value` với `{"text":…,"replace":…}`.
    - `press_keycode(code)`: `POST …/appium/device/press_keycode` với `{"keycode":code}`.
    - `long_press(x_px, y_px, ms)` và `tap_count(x_px, y_px, count)`: qua `/actions`.
  - Phân loại lỗi `Delivery` giữ nguyên quy tắc của `U2Client::call`.
  - Hằng số keycode trong `ops`: `HOME = 3`, `BACK = 4`, `APP_SWITCH = 187`, `POWER = 26`, `VOLUME_UP = 24`, `VOLUME_DOWN = 25`, `ENTER = 66`, `WAKEUP = 224`.
  - Bản giả `ictl_android::fake::FakeDevice`:
    - bọc `FakeSurface` (mọi hàm `Surface` chuyển tiếp sang nó);
    - có hàng đợi kịch bản `with_focused`, `with_shell(cmd_prefix, output)`, `with_ime(bool)`, `fail_op(name, Failure)`;
    - ghi lại mọi thao tác: `ops() -> Vec<String>`.
- [ ] **Step 1: Viết test trước.**
  - **Test trong `u2/tests.rs`**, dùng server giả HTTP có sẵn:
    - `find_focused_uses_uiautomator_selector`: kiểm đúng body. `no such element` → `None`.
    - `set_value_sends_replace_flag`: hai lần gọi với `replace` là `true` và `false`; body gửi đi đúng.
    - `press_keycode_body`: body là `{"keycode":66}`.
    - `long_press_holds_for_ms`: chuỗi `/actions` có `pause` 1500 với `secs = 1.5`.
    - `tap_count_is_one_gesture`: `count = 3` gửi **một** request `/actions` có 3 cặp down/up.
    - `failed_keycode_is_sent_once`: agent đóng kết nối sau khi nhận request. Đúng 1 request, lỗi mang `Delivery::Sent`/`Unknown` theo quy tắc hiện có.
  - **Test trong `surface/tests.rs`:**
    - `a_tap_after_a_half_turn_is_refused`: cây đọc lúc rotation 90. Sau đó `screen()` thấy rotation 270 (cùng chiều ngang). `tap` trả `Failure::preflight` có chữ `"The display turned"` và không gửi input nào. Đây là carry phase 2 (90↔270).
    - `ime_read_with_exit_code_fails`: `settings get` trả exit 1 thì `connect` báo lỗi, không coi là "không có IME" (carry C14).
  - **Test trong `identity.rs`:** `lease_file_name_golden` ghim giá trị của `DeviceId::Emulator("Pixel_9a")` và `DeviceId::Real("0A1B2C3D4E5F")`. Chạy hàm một lần để lấy giá trị thật, rồi ghi literal vào test (carry C4).
  - **Test trong `fake.rs`:** `fake_records_ops_in_order`.
- [ ] **Step 2: Chạy** `cargo test -p ictl-android --all-features`. Kỳ vọng FAIL vì chưa có code.
- [ ] **Step 3: Cài.** Guard 90↔270 làm như sau:
  - `AndroidSurface` nhớ `rotation` của lần `tree()` gần nhất.
  - Trong `tap`, `swipe`, `long_press`, `tap_count`, nếu `screen()` vừa thấy rotation khác giá trị đó thì trả `Failure::preflight`, câu song ngữ: `"屏幕转了方向（{a}° → {b}°），没有点按；请重新读取界面" / "The display turned ({a}° → {b}°), nothing was tapped; read the screen again"`.
- [ ] **Step 4: Kiểm trên emulator.** Mở rộng `tests/agent_on_device.rs` bằng test `#[ignore]` tên `ops_on_emulator`. Test này mở Settings, chạm ô tìm kiếm, gọi `focused_field` (có), `set_text("wifi", replace=true)`, đọc lại `element_text` == `"wifi"`, gọi `key(BACK)`, rồi `ime_shown` (false).
  - Lệnh: `ICTL_ANDROID_SERIAL=emulator-5554 ICTL_U2_SERVER_APK=… ICTL_U2_TEST_APK=… cargo test -p ictl-android --test agent_on_device -- --ignored ops_on_emulator`. Kỳ vọng PASS.
  - Endpoint nào của v10.6.6 khác với trên thì sửa theo thực tế, và ghi lại trong report.
- [ ] **Step 5: Chạy các lệnh bắt buộc**, rồi commit `feat(android): agent text, key and long-press calls behind an AndroidOps trait`.

### Task D2: Crate `ictl-android-daemon`, socket và `ICTL_PLATFORM`

**Files:**
- Create:
  - `crates/ictl-android-daemon/Cargo.toml`
  - `src/lib.rs`, `src/config.rs`, `src/server.rs`, `src/core.rs`
  - `tests/server.rs`
- Modify:
  - `Cargo.toml` (members, workspace.dependencies)
  - `.github/workflows/ci.yml:72`
  - `crates/ictl-protocol/src/env.rs` (thêm hằng số và mục `ALL`)
  - `website/guide/configuration.md`, `website/en/guide/configuration.md`, `packaging/env.example`
  - `apps/iphone-control/Cargo.toml`, `apps/iphone-control/src/main.rs` (nhánh `Command::Daemon`, khoảng dòng 529)

**Interfaces:**
- Consumes:
  - `ictl_protocol::{RequestEnvelope, Request, Response, DaemonSnapshot, InstanceIdentity, maintenance, instance}`;
  - `ictl_fs::{open_lock_file, FileLock}`.
- Produces:
  - Biến môi trường (hằng số trong `env.rs`, `Kind::Setting`):
    - `PLATFORM = "ICTL_PLATFORM"`, `in_settings_file: true`. Giá trị là `ios` (mặc định) hoặc `android`.
    - `U2_SERVER_APK = "ICTL_U2_SERVER_APK"`, `in_settings_file: false`.
    - `U2_TEST_APK = "ICTL_U2_TEST_APK"`, `in_settings_file: false`.

    Mỗi biến có một dòng trong bảng ở hai trang configuration, viết cùng kiểu với các dòng hiện có.
  - `pub struct Config { data_dir, root, instance: Option<String>, instance_id: String, socket: PathBuf, device: Option<String> /* IPHONE_UDID */, agent_apks: (PathBuf, PathBuf), offline_alert: Duration, maintenance_dir: Option<PathBuf> }`. `maintenance_dir` có giá trị (`Some`) thì lease bảo trì lấy bằng `maintenance::shared_in(dir)`, còn `None` thì bằng `maintenance::shared()`. Test luôn đặt `Some(tempdir)` để không chạm vào khóa thật của máy.
  - `Config::from_env(data_dir: &Path) -> Config`: layout lấy bằng `ictl_protocol::instance::resolve_layout_with_anchor`, giống `ictl-daemon/src/config.rs:216`.
  - Đường dẫn APK mặc định là `<root>/android-agent/v10.6.6/server.apk` và `…/test.apk`. Hai biến `U2_*_APK` ghi đè.
  - `Config::devices_dir() = root/"android-devices"`, `Config::state_file() = data_dir/"android-state.json"`.
  - `pub async fn run(cfg: Config) -> anyhow::Result<()>`. Làm theo thứ tự của `ictl-daemon/src/lib.rs:59-101`:
    1. khóa instance (`instance::try_lock`), cho instance có tên;
    2. khóa `<socket>.lock` (cùng cơ chế với `try_lifecycle_lock`/`single_instance` ở `lib.rs:136-181`, viết lại trong crate này);
    3. bind với `umask(0o077)` rồi `0600`;
    4. xóa `<socket>.stopping`.
  - Vòng phục vụ: một dòng JSON mỗi request, tối đa `MAX_REQUEST_LINE` 1 MiB, idle 30 s, ghi 10 s, tối đa 256 kết nối. Mỗi request lấy lease `maintenance::shared()`, trừ `Request::Daemon`. Khi dừng: ghi `<socket>.stopping`, rồi xả kết nối trong 3 s.
  - `Request::Daemon` trả `DaemonSnapshot`, có `instance {name, id, data_dir, root, registry, socket}`, `version = env!("CARGO_PKG_VERSION")`, `pid`, `maintenance`, `task_opening`, `state`.
  - `pub struct Daemon` trong `core.rs` (Arc, giữ `Mutex<Inner>`). Task này chỉ có snapshot, `Status`, và `Response::error` cho request chưa cài.
  - Trong app:

    ```rust
    Command::Daemon => match ictl_protocol::env::get(ictl_protocol::env::PLATFORM).as_deref() {
        Some("android") => { let mut cfg = ictl_android_daemon::Config::from_env(&cli.data_dir); cfg.socket = cli.socket; ictl_android_daemon::run(cfg).await }
        _ => { /* ba dòng hiện có, không đổi */ }
    }
    ```

    Giá trị khác `ios`/`android`/rỗng thì báo lỗi song ngữ và thoát. Không âm thầm chạy iOS.
- [ ] **Step 1: Viết test trước** trong `tests/server.rs`. Daemon chạy trong cùng process, trên `tempfile::TempDir`, với `Config` dựng tay (không cần thiết bị).
  - `daemon_request_returns_snapshot`: `ictl_protocol::client::call(socket, &Request::Daemon, 5s)` trả `DaemonSnapshot` có `version == CARGO_PKG_VERSION` và `pid` của process.
  - `socket_is_private`: mode của file socket là `0o600`.
  - `second_daemon_on_same_socket_is_refused`: lần `run` thứ hai báo lỗi chứa `"A daemon is already running"`.
  - `oversized_line_is_rejected_without_crash`: dòng 2 MiB bị từ chối. Sau đó một `Request::Daemon` vẫn được trả lời.
  - `status_without_device_says_absent`: `Request::Status` trả `Response::Text`, chữ bắt đầu bằng `"Daemon: "`, và `Data::Status` có `wda_ready == false`.
- [ ] **Step 2: Viết test cho app.** Thêm `daemon_platform_value_is_checked` vào test hiện có của `main.rs`, hoặc tách hàm `fn platform(v: Option<&str>) -> Result<Platform, String>` rồi test: `None` → `Ios`, `"ios"` → `Ios`, `"android"` → `Android`, `"x"` → lỗi.
- [ ] **Step 3: Chạy** `cargo test -p ictl-android-daemon -p iphone-control -p ictl-protocol`. Kỳ vọng FAIL.
- [ ] **Step 4: Cài.** Lint `the_documentation_matches_the_list` và `the_code_uses_the_names_from_here` phải PASS.
- [ ] **Step 5: Chạy các lệnh bắt buộc.** Kiểm `git diff --stat main -- crates/ictl-protocol apps website packaging`: chỉ có các thay đổi đã liệt kê. Rồi commit `feat(android-daemon): crate, socket and ICTL_PLATFORM daemon selection`.

### Task D3: Lease và registry Android

**Files:**
- Create: `crates/ictl-android-daemon/src/lease.rs`, `src/registry.rs`
- Test: trong từng file (`mod tests`)

**Interfaces:**
- Consumes: `ictl_android::identity::{DeviceId, lease_file_name}`, `ictl_fs`, `ictl_protocol::instance::{registry_dir, scan}`.
- Produces:
  - `pub struct Holder { by: String /* "instance:<name>" | "instance:default" */, pid: u32, name: String, model: String, android: String }`. Ghi dạng JSON, đệm khoảng trắng cho đủ 512 byte, ở offset 0 của file lock. Cách này giống `ictl-daemon/src/lease.rs`.
  - `pub fn try_claim(dir: &Path, id: &DeviceId, holder: &Holder) -> io::Result<Claim>`. `pub enum Claim { Got(Lease), Held(Option<Holder>) }`. Thử 3 lần, cách nhau 5 ms. Hint của pid đã chết thì bỏ qua (`kill(pid, 0)`).
  - `Lease::is_for(&DeviceId) -> bool`.
  - `pub fn android_registry_dir() -> io::Result<PathBuf>` = thư mục `instances-android` nằm cạnh `instance::registry_dir()` (cùng thư mục cha).
  - `pub fn restricted(cfg: &Config) -> bool` = instance mặc định **và** có ít nhất một instance có tên trong `android_registry_dir()`. Không đọc được registry cũng tính là có.
- [ ] **Step 1: Viết test trước:**
  - `claim_twice_is_held_with_hint`: lần claim thứ hai thấy `Held(Some(h))` với `h.by == "instance:a"`.
  - `lease_file_name_is_used`: file lock nằm ở `dir/<lease_file_name(id)>.lock`.
  - `dead_holder_hint_is_ignored`: pid không tồn tại (`u32::MAX - 1`) thì thấy `Held(None)`.
  - `restricted_only_for_default_with_named_android_instances`: `instances-android/` có `x.env` → `true`. `instances/` (của iOS) có `y.env` → `false`, vì instance iOS không ảnh hưởng tới Android.
- [ ] **Step 2: Chạy, xem FAIL, cài, chạy lại** cùng các lệnh bắt buộc. Kỳ vọng PASS.
- [ ] **Step 3: Commit** `feat(android-daemon): device lease and the android instance registry`.

### Task D4: Tìm thiết bị, chọn thiết bị và trạng thái

**Files:**
- Create: `crates/ictl-android-daemon/src/devices.rs`, `src/state.rs`
- Modify: `src/core.rs`, `src/server.rs` (đánh thức `tick` mỗi khi `track_devices` báo thay đổi)
- Test: trong từng file

**Interfaces:**
- Consumes: `Adb::{devices, track_devices, getprops}`, `identity::{device_id, group, Device}`, D3.
- Produces:
  - `pub fn pick(found: &[Device], pinned: Option<&str>, selected: Option<&str>, current: Option<&DeviceId>) -> Pick`, với `pub enum Pick { Device(DeviceId), Waiting, NeedsSelection, Offline(DeviceId) }`. Đây là hàm thuần.
    - Có `pinned` (`IPHONE_UDID`) thì chỉ được chọn đúng máy đó. Không thấy máy thì `Offline`.
    - Không có `pinned` mà có `selected` (đã lưu) thì chọn như với `pinned`.
    - Nếu không: giữ `current` khi máy đó còn cắm; nếu không thì lấy máy đầu tiên.
    - `restricted` thì luôn trả `NeedsSelection`, trừ khi đang giữ `current`.
  - `pub fn state_of(endpoint: &EndpointState) -> Option<DeviceState>`: `Unauthorized` → `NeedsTrust`, `Offline` → `Absent`, `NoPermissions(_)` → `NeedsTrust`. Lý do cụ thể ghi vào `DaemonSnapshot.state_reason`.
  - `pub fn device_info(id: &DeviceId, props: &BTreeMap<String, String>) -> DeviceInfo`:
    - `udid` = `id.to_string()`;
    - `name` = tên AVD (với emulator), nếu không thì `ro.product.model`;
    - `product_type` = `ro.product.model`;
    - `product_version` = `ro.build.version.release`.
  - `pub fn device_label(info: &DeviceInfo) -> String` = `"{name} ({product_type} Android {product_version}, {udid})"`.
  - `ListedDevice.links`: USB → `"usb"`, `ip:port` → `"wifi"`, emulator → `"emulator"` (spec 5.14).
  - Lựa chọn được lưu ở `Config::state_file()` dưới dạng `{"selected": "<id>"}`. File ghi atomic với mode 0600.
- [ ] **Step 1: Viết test trước.**
  - `pick_pinned_never_falls_back`: ghim `emulator:A`, chỉ thấy `emulator:B` → `Offline(emulator:A)`.
  - `pick_keeps_current_while_connected`: đang giữ B, cắm thêm A → vẫn B.
  - `two_emulators_same_avd_is_not_picked`: `group` trả cảnh báo và không có thiết bị nào → `Waiting`. Cảnh báo phải hiện trong `state_reason`.
  - `restricted_default_needs_selection`.
  - `unauthorized_maps_to_needs_trust`.
  - `label_says_android`: `"Pixel_9a (sdk_gphone64_arm64 Android 16, emulator:Pixel_9a)"`.
  - `emulator_listed_with_emulator_link`.
- [ ] **Step 2: Chạy, xem FAIL, cài, chạy lại** cùng các lệnh bắt buộc. Kỳ vọng PASS.
- [ ] **Step 3: Commit** `feat(android-daemon): find, pick and describe the device`.

### Task D5: Vòng đời agent

**Files:**
- Create: `crates/ictl-android-daemon/src/supervise.rs`
- Modify: `src/core.rs`
- Test: trong file

**Interfaces:**
- Consumes: `agent::{ensure_installed, start, wait_ready, alive}`, `U2Client::new_session`, `AndroidSurface::connect`, D4.
- Produces:
  - `TICK = 10 s`, `BACKOFF_START = 60 s`, `BACKOFF_MAX = 300 s`, `MISSES_LIMIT = 3`, `AGENT_READY_WAIT = 30 s`. Các giá trị lấy theo `ictl-daemon/src/machine.rs` và `supervise.rs`.
  - Máy trạng thái thuần `pub struct AgentMachine`. Hàm `on_tick(&mut self, now: Instant, health: Health) -> AgentAction`, với:
    - `pub enum Health { Ready, Missed, NotRunning }`
    - `pub enum AgentAction { None, Start, Restart }`

    Quy tắc:
    - Lần đầu thì `Start`.
    - Liên tiếp `MISSES_LIMIT` lần `Missed` thì `Restart`.
    - `Start` thất bại thì backoff 60, 120, 240, 300, 300… giây.
    - `Ready` thì reset backoff.
  - `Daemon::tick()`: liệt kê thiết bị (D4), giữ lease (D3). Khi có thiết bị mới:
    - đọc props;
    - `ensure_installed`, chỉ khi `agent::installed_version` khác (C7). Thiếu file APK thì trạng thái là `WdaStarting { last_error: "<song ngữ: không tìm thấy APK agent ở {path}; đặt ICTL_U2_SERVER_APK/ICTL_U2_TEST_APK>" }`;
    - `start`, `wait_ready(AGENT_READY_WAIT)`, `new_session()`, `AndroidSurface::connect`.

    Trạng thái lúc đang khởi động là `WdaStarting { last_error }`, còn sau đó là `Ready`. Mỗi tick kiểm sức khỏe bằng `alive()`.
  - Máy rút ra (offline): đóng surface. Ở chế độ tự động thì nhả lease. Trạng thái là `Absent`.
- [ ] **Step 1: Viết test trước** cho `AgentMachine`, dùng thời gian giả:
  - `healthy_agent_is_never_restarted`: 100 tick đều `Ready` → không có `Restart` (carry C7).
  - `three_misses_restart`: `Missed` ×2 rồi `Ready` thì không restart. `Missed` ×3 thì `Restart`.
  - `start_failures_back_off`: các lần thử lại cách nhau đúng 60, 120, 240, 300, 300 s.
  - `missing_apk_reports_path`: thiếu file APK thì `last_error` chứa đường dẫn.
- [ ] **Step 2: Chạy, xem FAIL, cài, chạy lại** cùng các lệnh bắt buộc.
- [ ] **Step 3: Kiểm trên emulator.** Viết test `#[ignore]` tên `daemon_gets_ready_on_emulator` trong `tests/emulator.rs`. Chạy `run()` với `IPHONE_UDID=emulator:<avd>`. Trong 60 s, `Request::Status` phải cho `wda_ready == true`. Sau đó `am force-stop io.appium.uiautomator2.server`; trong 60 s phải lại `Ready`. Kỳ vọng PASS.
- [ ] **Step 4: Commit** `feat(android-daemon): keep the UiAutomator2 agent running`.

### Task D6: Đường xử lý request và điều khiển task

**Files:**
- Create: `crates/ictl-android-daemon/src/dispatch.rs`, `src/scope.rs`
- Modify: `src/server.rs` (các request `TaskOpen`/`TaskEvents` dạng stream), `src/core.rs`
- Test: `crates/ictl-android-daemon/src/dispatch/tests.rs`

**Interfaces:**
- Consumes: `ictl_tasks::{Tasks, Admission, Still, scope_check, Check, Target, observes}`, `ictl_android::fake::FakeDevice`.
- Produces:
  - `Daemon::handle(self: &Arc<Self>, req: Request, queued_at: Instant, ctx: CallCtx) -> Response`. Thứ tự giống `ictl-daemon/src/core/dispatch.rs:9-89`:
    1. `Daemon`;
    2. `check_request`;
    3. `tasks.handle`;
    4. `tasks.admit`;
    5. `scope_gate`;
    6. `auto_step`;
    7. khóa thiết bị;
    8. `still`;
    9. kiểm `expect_udid` và bỏ request quá `STALE` = 30 s;
    10. xử lý cache trước hành động;
    11. gọi tool;
    12. xử lý cache sau hành động;
    13. `auto_step_done`.

    `CallCtx` có các trường giống iOS (`core.rs:52`).
  - `check_request`:
    - Chép nguyên văn giới hạn và chữ báo lỗi từ `ictl-daemon/src/core/dispatch.rs` (`check_request`, khoảng dòng 1196 trở đi). Lỗi trả `with_failure(Delivery::NotSent, FailureStage::Preflight)`.
    - Riêng `PressButton` nhận `home|back|recents|lock|volume_up|volume_down` (thêm `volume-up`/`volume-down` như iOS). Chữ lỗi: `"button must be home / back / recents / volume_up / volume_down / lock"`.
  - Các request **không có trên Android** trả `Response::error`, câu song ngữ `"安卓设备不支持这个操作（{op}）" / "Not available on Android ({op})"`, kèm `NotSent`/`Preflight`. Gồm: `Resign`, `SetupStep`, `PinCurrent`, `WdaForward`, `MjpegStream`, `ScreenStream`, `WebTargets`, `WebEval`, `Wifi`, `WifiList`, `UnlockReset`, `UnlockResetDevice`, `Touch`, `Doctor`. Viewer dùng ảnh chụp (spec 5.13) và nằm ngoài phạm vi 3a.
  - Phần scope (`scope.rs`):
    - Lúc mở task, các package launcher (`OemProfile.launcher_packages`) và `com.android.systemui` được thêm vào `apps` truyền cho `Tasks::open`. Vai trò của chúng tương đương `SPRINGBOARD` bên iOS.
    - `Check::Foreground` dùng `Surface::foreground()`.
    - `Check::Launch(app)` resolve package bằng hàm `resolve_app` của D10.
  - Phần cache:
    - Trước hành động: `before_action = seen.take_fresh()`, `repeats.start`, xóa `swiped_tree` và `screenshot`.
    - Sau hành động: `elements = None`, trừ `TapElement` có `max_age_ms > 0`.

    Quy tắc chép theo iOS (`dispatch.rs`, nhánh `Lane::Device`).
- [ ] **Step 1: Viết test trước** với `FakeDevice` và `Tasks::load(None)`:
  - `untasked_tap_is_refused_while_a_task_runs`: mở task, gửi `Tap` không có token → `Response::Error`, `failure == {NotSent, Preflight}`, và fake không ghi nhận input nào.
  - `task_tap_is_admitted_and_stepped`: cùng tình huống nhưng có token → chạm 1 lần, sinh `auto_step`/`auto_step_done`.
  - `expect_udid_mismatch_is_refused`: chữ lỗi chép từ iOS.
  - `stale_queued_action_is_dropped`: `queued_at` cách đây 31 s → lỗi `NotSent` theo chữ iOS. Fake không ghi nhận input.
  - `ios_only_request_says_not_on_android`: `Resign { force: true }`.
  - `bad_button_is_preflight`: `PressButton { button: "menu" }`.
  - `launcher_is_in_task_scope`: task có `apps = ["com.example"]`, foreground là launcher → hành động không bị chặn vì scope.
- [ ] **Step 2: Chạy, xem FAIL, cài, chạy lại** cùng các lệnh bắt buộc.
- [ ] **Step 3: Commit** `feat(android-daemon): request pipeline with task admission and scope`.

### Task D7: Tool đọc màn hình (status, screenshot, list, settle, wait, scroll, alert)

**Files:**
- Create: `crates/ictl-android-daemon/src/tools/mod.rs`, `tools/observe.rs`, `tools/alert.rs`
- Test: `crates/ictl-android-daemon/src/tools/tests/observe.rs`

**Interfaces:**
- Consumes: `ictl_behavior::run::{list_elements, settle, wait_for, scroll_collect, SHOT_VIA}`, `ictl_imaging::answer`, `ictl_behavior::notes`, `OemProfile.dialog_packages`, `system::focus_owner`.
- Produces:
  - `status(g) -> (String, StatusData)`:
    - Có dòng đầu `"Daemon: {state.describe()}"`. Nếu `Ready` thì thêm các dòng `"Agent ready: {true|false}\nLocked: {lock}\nForeground app: {pkg}\nScreen: {w}x{h} points\nPlatform: Android {ver} · {oem}{ (not verified on this maker)}"`.
    - `StatusData` có `wda_ready` = agent đã sẵn sàng, `native = false`.
  - `screenshot(g, region, max_age_ms) -> Response::Image`:
    - Cache theo `max_age_ms` như `ictl-daemon/src/tools/mod.rs:501`.
    - Ảnh qua `ictl_imaging::answer(png, screen, region, SHOT_VIA)` trên blocking thread.
    - Màn hình FLAG_SECURE ra ảnh toàn màu đen. Khi đó caption thêm `" (the screen is protected and shows black)"`.
  - `list_elements`, `settle`, `wait_for`, `WaitForDisappearance`: bọc `run::*`.
    - Thêm chặn `keep_locked`, chép chữ iOS `"The phone is locked: it isn't unlocked for someone who only watches"`.
    - Mọi tool đi qua `ensure_unlocked` (D8) trước.
  - `scroll_collect`:
    - Bọc `run::scroll_collect`.
    - Kiểm `x` với chữ iOS (`tools/scroll.rs`).
    - Carry gesture nav: `x` được kẹp vào `[EDGE_MARGIN, width − EDGE_MARGIN]`, với `EDGE_MARGIN = 24.0` dp. Bị kẹp thì thêm một câu ghi chú.
  - `alert_check(g) -> (String, Option<String>)`:
    - Có hộp thoại khi `focus_owner` thuộc `profile.dialog_packages`, là `android` (ANR), hoặc cây có `Tree::alert()` mà cửa sổ do SystemUI sở hữu.
    - `text` lấy từ `Tree::alert()`, nếu không có thì từ chữ đầu tiên của cửa sổ đó.
    - Chữ trả về = `alert_msg`, chép nguyên văn từ `ictl-daemon/src/tools/observe.rs` (bản tiếng Anh `"\nNote: a system alert is on screen: “{text}”, taps and swipes land on the alert; first tap a button on the alert with iphone_tap_element"`).
    - Dispatch bọc kết quả thành `Data::Alert { text }`.
- [ ] **Step 1: Viết test trước** với `FakeDevice` (cây lấy từ fixture `ictl-android/tests/fixtures/tree/*`):
  - `status_ready_lines`: khóa chính xác chữ tiếng Anh.
  - `screenshot_reuses_cache_within_max_age`: hai lần gọi, `max_age_ms = 1000` → chỉ một `screenshot_png`.
  - `keep_locked_list_is_refused_when_locked`.
  - `scroll_x_is_kept_off_the_edge`: `x = 2` → nét vuốt bắt đầu ở `x = 24`, câu trả về có ghi chú.
  - `permission_dialog_is_an_alert`: `focus_owner = com.google.android.permissioncontroller`, cây là `permission-dialog.xml` → chữ khớp `alert_msg`.
  - `app_in_front_is_not_an_alert`: focus là package của app → `("", None)`.
- [ ] **Step 2: Chạy, xem FAIL, cài, chạy lại** cùng các lệnh bắt buộc.
- [ ] **Step 3: Commit** `feat(android-daemon): status, screenshot, element and alert tools`.

### Task D8: Cử chỉ và mở khóa khi không có mã

**Files:**
- Create: `crates/ictl-android-daemon/src/tools/gesture.rs`, `src/unlock.rs`
- Test: `crates/ictl-android-daemon/src/tools/tests/gesture.rs`

**Interfaces:**
- Consumes: `AndroidOps::{tap_count, long_press, key}`, `Surface::{tap, swipe, lock_state}`, `run::tap_element`, `Caches::swiped_tree`.
- Produces:
  - `ensure_unlocked(g) -> Result<Option<Duration>, Failure>`:
    - `lock_state` báo không khóa thì `None`.
    - Báo khóa thì gửi `WAKEUP`, `shell("wm dismiss-keyguard")`, rồi đọc lại.
      - Đã mở → `Some(took)`. Câu trả lời thêm ghi chú iOS `" (the phone was locked and was unlocked first, which took {:.1} s)"`.
      - Vẫn khóa, tức máy có mã → `Failure::preflight`, câu song ngữ `"手机已锁定且设有锁屏密码，安卓版暂不支持自动解锁；请手动解锁" / "The phone is locked with a passcode; automatic unlock isn't available on Android yet, unlock it by hand"`. Trạng thái là `NeedsUnlock`.
    - `uncertain` thì đi tiếp như iOS.
    - Kết quả được cache `UNLOCK_CACHE_TTL = 1.5 s`.
  - `tap(g, x, y, count, view)`:
    - Kiểm `expect_view` với `geometry().id`. Sai thì báo chữ iOS `"The display changed or its geometry is unavailable. Retry on the new picture."`.
    - `count` trong khoảng `1..=MAX_TAP_COUNT`.
    - Chữ trả về `"Tapped (x,y)"` hoặc `"Tapped (x,y), {count} times"`, định dạng số như iOS (`fmt_g`).
  - `tap_sequence` có cùng ngữ nghĩa như bên iOS.
  - `long_press(g, x, y, seconds, view)` → `"Long-pressed ({x},{y}) for {s} s"`.
  - `swipe(g, from, to, seconds, hold, view, watched)`:
    - Trả `"Swiped (x,y) → (x,y)"`, có `hold` thì thêm `", held {} s first"`.
    - Khi không `watched`: `wait_scrolled` tối đa `SCROLL_SETTLE = 2.5 s`, đọc cây mỗi 30 ms (cây ít hơn 12 element thì không chờ). Rồi lưu `swiped_tree`, và thêm ghi chú iOS khi danh sách vẫn đang chạy.
    - `hold > 0`: một chuỗi actions down, pause(hold), move, up. Thêm hàm này vào `AndroidOps` nếu D1 chưa có.
  - `tap_element`: bọc `run::tap_element`. `outcome.tapped_nothing` = trượt.
- [ ] **Step 1: Viết test trước:**
  - `locked_with_passcode_sends_nothing`: `lock_state` khóa hai lần liên tiếp → `Tap` lỗi `NotSent`/`Preflight`, các thao tác ghi nhận chỉ có `key(224)` và `shell(wm dismiss-keyguard)`, không có chạm nào.
  - `locked_without_passcode_unlocks_then_taps`: câu trả lời có ghi chú mở khóa.
  - `stale_view_token_is_refused`.
  - `double_tap_is_one_gesture`: đúng một `tap_count(…, 2)`.
  - `swipe_waits_until_list_stops`: cây giả thay đổi rồi đứng yên → `swiped_tree.still == true`.
  - `failed_tap_is_not_resent`: fake trả lỗi `Sent` → đúng 1 lần chạm, lỗi mang `Sent`.
- [ ] **Step 2: Chạy, xem FAIL, cài, chạy lại** cùng các lệnh bắt buộc.
- [ ] **Step 3: Commit** `feat(android-daemon): gestures and passcode-free unlock`.

### Task D9: Gõ chữ

**Files:**
- Create: `crates/ictl-android-daemon/src/tools/text.rs`
- Test: `crates/ictl-android-daemon/src/tools/tests/text.rs`

**Interfaces:**
- Consumes: `AndroidOps::{focused_field, set_text, input_text_ascii, key, ime_shown}`.
- Produces: `type_text(g, text, submit, field_verified: &mut Option<bool>) -> Result<String, Failure>` và `replace_text(g, text, submit) -> Result<(String, Delivery), Failure>`. Theo spec 5.7 và `ictl-daemon/src/tools/input/text.rs`.
  1. **Preflight (#32).** `ime_shown == false` **và** `focused_field == None` → `Failure::preflight` với chữ iOS `"No keyboard on screen (no text field has focus), nothing typed; tap a text field first and check with a screenshot that the keyboard is up"`.
  2. **`type_text`.** `set_text(id, text, replace=false)`: agent tự đọc chữ đang có rồi nối thêm.
     - Field không nhận `setText`: agent báo lỗi trước khi ghi, tức `NotSent`. Khi đó chữ toàn ASCII thì dùng `input_text_ascii`; có ký tự ngoài ASCII thì `Failure::preflight` `"This field doesn't accept text from the agent and the text isn't plain ASCII; nothing was typed"`.
     - **Lỗi `Sent`/`Unknown` không bao giờ chuyển sang đường dự phòng.**
  3. **Đọc lại.** Tối đa 2 lần, cách nhau 300 ms: `element_text` phải kết thúc bằng `text`, khi đó `field_verified = Some(true)`. `SecureTextField` thì không đọc lại, để `field_verified = Some(false)` và thêm ghi chú iOS `"(field contents could not be verified; inspect the screen)"`. Đọc ra sai thì `Failure::readback(mismatch)` với chữ iOS.
  4. **`submit`.** Gửi `key(ENTER)` sau khi gõ. Bước này lỗi thì `Failure::action(Sent, Send, "Text typed…, pressing Return failed: {e}")`, chép chữ iOS.
  5. **`replace_text`.**
     - Field `SecureTextField` → preflight với chữ iOS.
     - Field khác loại → `"The focused element is a {}, not a text field; nothing was replaced"`.
     - Gọi `set_text(replace=true)`, rồi đọc lại tối đa 5 lần, cách nhau 300 ms.
     - Chỉ gửi Return sau khi đã đọc lại khớp.
  6. **Chữ thành công:** `"Typed {n} characters{note}{ and pressed Return}"` và `replaced(...)`, chép từ iOS.
- [ ] **Step 1: Viết test trước:**
  - `no_focus_no_keyboard_types_nothing`: lỗi `NotSent`/`Preflight` (#32), không có thao tác nào được ghi nhận.
  - `unicode_goes_through_set_text`: `"Xin chào"`.
  - `ascii_fallback_only_when_agent_refused_before_sending`.
  - `sent_set_text_is_not_retyped`: fake trả lỗi `Sent` → không có `input_text_ascii`, lỗi mang `Sent`.
  - `non_ascii_without_set_text_is_refused`.
  - `secure_field_not_read_back`.
  - `submit_failure_after_typing_is_sent`.
  - `replace_reads_back_before_return`.
- [ ] **Step 2: Chạy, xem FAIL, cài, chạy lại** cùng các lệnh bắt buộc.
- [ ] **Step 3: Commit** `feat(android-daemon): type and replace text with readback`.

### Task D10: Nút và app

**Files:**
- Create: `crates/ictl-android-daemon/src/tools/keys.rs`, `tools/apps.rs`
- Test: `crates/ictl-android-daemon/src/tools/tests/{keys,apps}.rs`

**Interfaces:**
- Consumes: `AndroidOps::{key, shell, install}`, `Surface::{foreground, lock_state}`, `OemProfile.{launcher_packages, dialog_packages, install_confirm_packages}`.
- Produces:
  - `press_button(g, button, watched) -> Result<(String, bool), Failure>`. Bảng ánh xạ phím ở spec 5.11.
    - `home`: chờ launcher lên foreground, `HOME_SETTLE = 2 s`, kiểm mỗi 150 ms → `"Pressed home"`. Hết giờ thì `"Pressed home, but the foreground is still {app}; take a screenshot"`.
    - `lock`: máy đã khóa thì không bấm (bấm POWER khi màn tắt sẽ làm sáng màn). Nếu chưa khóa thì `POWER`, rồi chờ `LOCK_WAIT = 3 s` cho tới khi khóa → `"Locked"`.
    - `back`, `recents`, `volume_*` → `"Pressed {button}"`.
  - `pub fn resolve_app(installed: &[String], app: &str) -> Result<String, String>`:
    - Nhận package id.
    - Nếu không phải package id thì là chuỗi con, không phân biệt hoa thường, của **đúng một** package.
    - Không thấy thì báo lỗi chép chữ iOS: `No app named "{app}"; see iphone_list_apps`.
    - Tra theo tên hiển thị để sang phase 4 (xem Quyết định cuối plan).
  - `list_apps(g, include_system)`:
    - `pm list packages` (thêm `-3` khi không `include_system`).
    - `AppData { name: <package>, bundle_id: <package> }`. Chữ trả về là các dòng `"{name}\t{package}"` như iOS.
    - Có cache, xóa sau `install_app`/`uninstall_app`.
  - `launch_app(g, app) -> (String, bool)`:
    - `cmd package resolve-activity --brief -c android.intent.category.LAUNCHER <pkg>` → `am start -n <component>`.
    - Kiểm foreground mỗi 500 ms, tối đa 8 s, rồi chia kết quả:
      - `Foreground`: package lên trước.
      - `Blocked(text)`: focus thuộc `dialog_packages`.
      - `Slow`.
    - Sau `Foreground`, chờ `settle_launched`: hai lần đọc cây giống nhau, tối đa 1 s, và ít nhất 800 ms kể từ lúc bắt đầu (#13).
    - Chữ trả về chép từ `ictl-daemon/src/tools/launch.rs`.
  - `terminate_app` → `am force-stop`, trả `"Terminated {pkg}"`.
  - `open_url`:
    - `am start -a android.intent.action.VIEW -d <url>` (url phải được quote shell an toàn).
    - Kiểm foreground mỗi 300 ms, tối đa 8 s. Foreground phải giống nhau hai lần liên tiếp và khác foreground trước đó.
    - Chữ trả về chép từ iOS.
  - `install_app(path)`:
    - Không giữ khóa thiết bị.
    - Thiếu file thì báo chữ iOS `"{path} not found (the path is on the machine that runs the daemon)"`.
    - Gọi `AndroidOps::install`. Lỗi giữ nguyên output của `pm`.
    - Trong lúc cài, focus thuộc `install_confirm_packages` thì báo như hộp thoại hệ thống.
  - `uninstall_app(app)`: tên phải khớp chính xác một package → `pm uninstall`.
- [ ] **Step 1: Viết test trước:**
  - `home_waits_for_launcher`.
  - `lock_when_already_locked_presses_nothing`.
  - `back_and_recents_keycodes`: 4 và 187.
  - `resolve_app_unique_substring`, `resolve_app_ambiguous_is_error`.
  - `launch_blocked_by_permission_dialog`.
  - `launch_slow_after_8s`.
  - `open_url_is_shell_quoted`: url `"https://x.test/?a=1&b='2'"` thành một tham số duy nhất.
  - `install_missing_file_message`.
  - `uninstall_requires_exact_package`.
- [ ] **Step 2: Chạy, xem FAIL, cài, chạy lại** cùng các lệnh bắt buộc.
- [ ] **Step 3: Commit** `feat(android-daemon): buttons and app tools`.

### Task D11: Log, crash, danh sách thiết bị và chọn thiết bị

**Files:**
- Create: `crates/ictl-android-daemon/src/tools/logs.rs`, `src/select.rs`
- Test: `crates/ictl-android-daemon/src/tools/tests/logs.rs`, `src/select.rs` (`mod tests`)

**Interfaces:**
- Consumes: `AndroidOps::shell`, D3, D4.
- Produces:
  - `app_logs(g, process, grep, since, limit, errors_only)`:
    - `logcat -d -v threadtime -T '<since as MM-DD HH:MM:SS.mmm>'`.
    - Lọc theo `process`. Process là package: lấy pid bằng `pidof <pkg>`; package không chạy thì lọc theo tag chứa `process`.
    - Lọc theo `grep` (không phân biệt hoa thường), và `errors_only` (mức E/F).
    - Lấy `limit` dòng cuối.
    - Giới hạn `since <= 3600`, `limit` trong `1..=1000`, chép chữ lỗi từ iOS (`check_request`).
  - `crash_reports(filter, name)`:
    - Đọc `logcat -b crash -d -v threadtime`, chia thành từng báo cáo. Mỗi báo cáo bắt đầu bằng `FATAL EXCEPTION` hoặc `*** *** ***`.
    - Tên báo cáo = `"{time}-{process}"`, `MAX_REPORT_CHARS` như iOS.
    - Các chữ `"Crash reports (newest first; pass one as name to read it):"`, `"No crash reports"` và `"No crash reports containing “{filter}”"` chép nguyên văn.
    - `name` có `/` hoặc `..` thì báo lỗi chép chữ iOS.
  - `list_devices_text(g, links) -> (String, Option<Data>)`:
    - Dòng đầu `"{n} connected, {mode}:"`, mỗi thiết bị một dòng có `"→ controlled "` cho máy đang điều khiển. Chép cấu trúc từ `ictl-daemon/src/devices.rs` (`list_devices_text`).
    - Bỏ phần auto-unlock. Thay bằng `"auto-unlock not available on Android yet"` một lần ở cuối.
  - `select_device(g, device, source)`:
    - `auto` → xóa lựa chọn đã lưu. Bị từ chối khi đã ghim `IPHONE_UDID` hoặc đang `restricted`.
    - `<id|tên|chuỗi con duy nhất>` → claim lease mới, nhả lease cũ, lưu lựa chọn.
    - Máy đang offline thì vẫn chọn trước được.
    - Chữ `"Switched to {label}; it stays selected from now on. …"`, `"Already controlling {label}; it stays selected from now on"` và chữ ghim `IPHONE_UDID` chép từ `ictl-daemon/src/switch.rs`. Phần thời gian WDA thay bằng `"the agent takes 5-30 seconds"`.
- [ ] **Step 1: Viết test trước:**
  - `logcat_since_and_limit`.
  - `errors_only_keeps_e_and_f`.
  - `crash_split_and_named`: fixture `crash-buffer.txt` lấy từ emulator, sau khi crash một app test do chính mình cài, đã làm sạch.
  - `crash_name_with_slash_refused`.
  - `select_pinned_refused_with_ios_wording`.
  - `select_offline_preselects`.
  - `list_marks_controlled`.
- [ ] **Step 2: Chạy, xem FAIL, cài, chạy lại** cùng các lệnh bắt buộc.
- [ ] **Step 3: Commit** `feat(android-daemon): logs, crash reports, device list and selection`.

### Task D12: Chạy đầu-cuối trên emulator, tài liệu

**Files:**
- Create: `crates/ictl-android-daemon/tests/emulator.rs` (mở rộng test của D5)
- Modify:
  - `CONTRIBUTING.md`: mục Android, thêm cách chạy daemon và test.
  - `docs/decisions.md`: D30.
  - `docs/dev/regression-cases.md`: thêm các dòng có tiền tố `[Android]` ở ô "坑".

**Interfaces:**
- Consumes: toàn bộ D1–D11.
- [ ] **Step 1: Viết test `#[ignore]` tên `eighteen_tools_on_emulator`.**
  - Test chạy `run()` trên socket tạm. `IPHONE_UDID` là emulator, đọc từ `ICTL_ANDROID_SERIAL` qua `identity::device_id`. Chờ `Ready`.
  - Sau đó gửi qua `ictl_protocol::client` lần lượt:
    1. `Status`;
    2. `ListDevices{links:true}`;
    3. `Screenshot`;
    4. `LaunchApp{"com.android.settings"}` → `"Launched"`;
    5. `ListElements` có chữ của Settings;
    6. `TapElement` vào ô tìm kiếm;
    7. `TypeText{"wifi"}` → `field_verified == Some(true)`;
    8. `ReplaceText{"bluetooth"}`;
    9. `WaitFor{"bluetooth"}`;
    10. `PressButton{back}` ×2;
    11. `Swipe`;
    12. `ScrollCollect{max_scrolls:3}`;
    13. `LongPress`;
    14. `Tap`;
    15. `PressButton{home}` → `"Pressed home"`;
    16. `ListApps`;
    17. `OpenUrl{"https://example.com"}`;
    18. `TerminateApp`;
    19. `AppLogs{since:60}`;
    20. `CrashReports`;
    21. `AlertCheck`;
    22. `SelectDevice{auto}`.
  - Install/uninstall dùng APK test của U2. Cài lại ngay sau khi gỡ, để agent không chết.
  - Mỗi bước kiểm `Response` không phải `Error`, và chữ bắt đầu bằng phần chữ iOS đã khóa ở các task trước.
- [ ] **Step 2: Chạy test.**
  - Lệnh: `ICTL_ANDROID_SERIAL=emulator-5554 ICTL_U2_SERVER_APK=… ICTL_U2_TEST_APK=… cargo test -p ictl-android-daemon --test emulator -- --ignored`. Kỳ vọng PASS.
  - Ghi thời gian của `ListElements` và của `Tap` kèm settle vào report, để so với ngưỡng spike: `list_elements ≤ 1.0 s`, `tap` + `then=elements` ≤ 1.5 s trên emulator.
- [ ] **Step 3: Chạy MCP bằng tay.**
  - Chạy daemon: `ICTL_PLATFORM=android iphone-control --socket /tmp/ictl-a.sock --data-dir /tmp/ictl-a daemon`.
  - Chạy MCP: `iphone-control --socket /tmp/ictl-a.sock mcp --local`, gửi `tools/call` cho `iphone_list_elements` và `iphone_tap_element` (dùng `tests/device/mcp_http.py`, hoặc gửi JSON-RPC qua stdio).
  - Kỳ vọng: kết quả giống test ở Step 1. Hướng dẫn MCP vẫn là bản iOS; sửa phần này thuộc 3b.
- [ ] **Step 4: Viết tài liệu.**
  - **D30** trong `docs/decisions.md`, gồm:
    - daemon Android là crate riêng, chọn bằng `ICTL_PLATFORM`;
    - registry `instances-android/`;
    - ánh xạ `DeviceState`: `WdaStarting` mang nghĩa agent đang khởi động, `NeedsTrust` mang nghĩa unauthorized;
    - các request bị từ chối trên Android;
    - tra app theo tên hiển thị để phase 4.
  - **Regression cases:**
    - `[Android]` không có ô nhập đang focus thì không gõ gì (#32);
    - `[Android]` `setText` đã gửi mà lỗi thì không gõ lại bằng `input text`;
    - `[Android]` không chạm vào màn hình khóa có mã;
    - `[Android]` agent khỏe không bị restart.
  - **CONTRIBUTING:** lệnh chạy daemon Android và test đầu-cuối. Chỉ dùng placeholder, không có serial thật.
- [ ] **Step 5: Chạy các lệnh bắt buộc.** Kiểm lần cuối `git diff --stat main -- crates/ictl-mcp crates/ictl-tasks crates/ictl-types crates/ictl-ui crates/ictl-viewer crates/ictl-update` rỗng. Rồi commit `test(android-daemon): eighteen tools end to end on the emulator; docs`.

---

## Quyết định của người viết plan (người dùng có thể đổi khi duyệt)

1. **Chia giai đoạn 3 thành 3a và 3b.** Mỗi plan cho ra phần mềm chạy được. Riêng 3a đã có 12 task. Phần đụng `ictl-mcp` và phần CI nằm ở 3b, nên 3a có thể merge trước, sau khi qua Required tests trên iPhone.
2. **`list_apps` trả package id làm tên.** Tra theo tên hiển thị để phase 4. Android không có cách đọc nhãn app rẻ qua adb mà không cài thêm gì. Nếu sai: agent phải gọi bằng package id, như đường Shell trong spec.
3. **Mở khóa:** 3a chỉ mở được máy không có mã (`WAKEUP` + `wm dismiss-keyguard`). Máy có mã thì báo lỗi trước khi gửi gì. Mở bằng mã là việc của phase 4.
4. **APK agent:** đọc từ `<root>/android-agent/v10.6.6/` hoặc từ `ICTL_U2_*_APK`. Đóng gói vào bản release là việc của phase 4. Agent đã cài sẵn và đúng SHA thì không cần file.
5. **Viewer:** trong 3a, `ScreenStream` và `Touch` trên Android bị từ chối (spec 5.13). Người dùng đã duyệt để viewer sang sau, nhưng nó là **plan kế tiếp ngay sau 3b**, vì tính năng này quan trọng. Hướng đã khảo sát cho bản đầu, chỉ sửa crate daemon Android, không đụng viewer:
   - `MjpegStream` phát từ ảnh chụp liên tục (2–5 hình/giây).
   - `Touch` `Down` trả lỗi kèm `retry_as_gesture`. Viewer khi đó chuyển sang gửi `Tap`/`Swipe` (`ictl-viewer/web/js/screen.js:154`).

   Bản mượt dùng H.264 qua `scrcpy-server` làm sau bản đầu này.
6. **Kiểu của protocol giữ nguyên:**
   - `wda_ready` mang nghĩa agent đã sẵn sàng;
   - `WdaStarting` mang nghĩa agent đang khởi động;
   - `DeviceInfo.product_version` là phiên bản Android.

   Không thêm biến thể hay trường mới, để daemon iOS và viewer không phải sửa.
