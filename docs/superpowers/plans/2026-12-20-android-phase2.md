# Android support — Giai đoạn 2 (`ictl-android` + tầng điều phối) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Dựng thư viện `ictl-android` (client adb server, client UiAutomator2, danh tính thiết bị, tọa độ dp, ánh xạ cây UI, `OemProfile`) và tầng điều phối generic trong `ictl-behavior` (trait `Surface` cùng các vòng lặp settle, list, wait, tap theo chữ, scroll_collect), chạy được trên emulator và Pixel qua một example, mà **không sửa một dòng nào** của code iOS.

**Architecture:** Spec mục 5.2–5.6 và 5.16. `ictl-android` là thư viện không có state machine. Nó nói giao thức adb server trực tiếp, không dùng `adb` CLI, và nói HTTP/1.1 với agent UiAutomator2 qua một stream adb `tcp:6790`, nên không mở cổng trên host. Cây uiautomator được ánh xạ thành `ictl_ui::Source` với `kind` theo từ vựng iOS, rồi đưa qua `Tree::of` có sẵn. Nhờ vậy lớp, vùng che và `tap_point` dùng chung mà không sửa `ictl-ui`. `ictl-behavior` thêm trait `Surface` và module `run`: các vòng lặp được port từ đường WDA của `ictl-daemon/src/tools/`. `ictl-android` cài `AndroidSurface`. Daemon Android (vòng đời, lease, registry, MCP, 18 tool) là giai đoạn 3, có plan riêng.

**Tech Stack:** Rust (workspace hiện có, khóa phiên bản theo D9; chỉ dùng dependency đã có: `tokio`, `serde`, `serde_json`, `quick-xml`, `base64`, `sha2`, `thiserror`, `tracing`, `regex`, `tempfile`), `appium-uiautomator2-server` v10.6.6.

**Spec:** `docs/superpowers/specs/2026-12-19-android-support-design.md`. Kết quả spike (đã duyệt 2026-12-20, giữ UiAutomator2): `docs/dev/android-spike-report.md` (nhánh `feat/android-spike`), nhất là mục 3, 5, 6, 10.

**Branch:** `feat/ictl-android`, tách từ `feat/ictl-behavior` (`46b36f6`), vì cần crate `ictl-behavior`. Worktree `../iphone-control-ictl-android`. Khi `feat/ictl-behavior` được merge thì rebase theo.

**Sau plan này:**
- Plan giai đoạn 3 (daemon Android trên emulator, lease và registry riêng, `ICTL_PLATFORM`, MCP theo nền tảng, 18 tool, job CI emulator, gõ chữ, `alert_check`) viết khi giai đoạn 2 xong.
- Plan giai đoạn 4 (máy thật: unlock, `doctor` theo OEM, Wi-Fi, supervise, thông báo) viết sau giai đoạn 3.

## Global Constraints

- **Đường dẫn iOS không đổi** (spec 5.0): `crates/ictl-daemon`, `crates/ictl-device`, `crates/ictl-wda`, `crates/ictl-ax`, `crates/ictl-sign`, `crates/ictl-unlock`, `crates/ictl-webinspector`, `crates/ictl-video`. Mỗi task kết thúc bằng `git diff --quiet main -- <các đường dẫn đó>` (exit 0).
- **Không sửa crate dùng chung** (`ictl-types`, `ictl-protocol`, `ictl-ui`, `ictl-imaging`, `ictl-l10n`, `ictl-fs`, `ictl-tasks`, `ictl-mcp`, `ictl-viewer`, `ictl-update`, `apps/iphone-control`). Giai đoạn này chỉ thêm crate mới, nên theo spec mục 7 chỉ cần CI. Nếu một task thấy bắt buộc phải thêm vào crate dùng chung, dừng task và báo controller.
- `Cargo.lock` chỉ được **thêm** mục `ictl-android`; không mục nào khác đổi. Feature `test-util` của `tokio` trong `[dev-dependencies]` được phép (đã dùng ở `ictl-daemon`).
- Crate mới dùng `version.workspace = true` và các trường workspace như `crates/ictl-behavior/Cargo.toml`. Thêm vào `members`, vào `[workspace.dependencies]` (`ictl-android = { path = "crates/ictl-android" }`), và vào vòng `cargo fmt` ở `.github/workflows/ci.yml:72`.
- Lệnh bắt buộc trước mỗi commit Rust:
  - `cargo fmt -p ictl-android -p ictl-behavior -- --check`
  - `cargo clippy --workspace --all-targets --all-features --locked -- -D warnings`
  - `cargo test --workspace --all-features --locked`
  - `RUSTDOCFLAGS="-D warnings" cargo doc -p ictl-android -p ictl-behavior --no-deps --all-features`
  - `python3 tests/check_behavior_sync.py --strict`
- Chuỗi hiển thị cho người dùng hoặc agent viết song ngữ bằng `ictl_l10n::tr!` / `trf!` (D12). Vòng lặp port từ iOS giữ **nguyên văn** chuỗi của bản gốc, cả hai ngôn ngữ.
- Tọa độ ra khỏi `ictl-android` luôn theo **dp** (`dp = px / (density / 160)`, density là override nếu có), theo hướng xoay hiện tại (spec 5.5).
- **Không gửi lại input:** một input đã ghi xuống stream mà lỗi timeout hoặc mất kết nối thì trả `Delivery::Sent` (hoặc `Unknown`), không bao giờ thử lại, kể cả qua đường khác (spec 5.4).
- Agent còn sống = `/status` sẵn sàng **và** đọc được cây trong 5 s. `/status` một mình không đủ (spike: agent zombie sau `adb tcpip`).
- Id emulator = `emulator:<ro.boot.qemu.avd_name>`. Mọi emulator có cùng `ro.serialno`, và `adb emu avd name` trả rỗng trên platform-tools 36, nên không dùng hai cái đó (spike mục 6).
- **Fixture không chứa dữ liệu cá nhân:** trước khi commit fixture lấy từ máy thật, thay tên tài khoản, email, số điện thoại, tên Wi-Fi bằng chữ giả. `grep -rniE "[a-z0-9._-]+@[a-z0-9-]+\.[a-z]" crates/ictl-android/tests/fixtures` phải rỗng.
- Android hỗ trợ: 11 (API 30) trở lên. Agent: `appium-uiautomator2-server` **v10.6.6**, cổng trên máy 6790. SHA-256: server `8ff760a2a86b487f53090fbdcd5b0360e67d02bb811887d527a9557b0d59c80d`, test `e6f729287d72351388fd66597c35b69988b9091a7011954bf92a55d416cb1e1c`.
- Commit bằng git identity của người dùng. Không thêm `Co-Authored-By` hay bất kỳ dòng ghi AI nào. Message dạng `type(scope): mô tả`.

## Review Focus

1. **Một cú chạm đã gửi mà lỗi bị gửi lại** (qua agent lần nữa, hoặc qua `input tap`), thành chạm hai lần. → test ở Task C6 (client trả `Sent` khi timeout sau khi ghi) và Task C12 (`tap_element` với `Surface` giả trả lỗi `Sent`: chạm đúng 1 lần, lỗi mang `Delivery::Sent`).
2. **Agent zombie:** `/status` `ready:true` nhưng đọc cây lỗi 500 hoặc treo. Coi là sống thì mọi tool cây UI treo 10 s rồi lỗi. → test ở Task C7.
3. **Hai emulator, hoặc emulator đổi cổng:** id phải đi theo tên AVD. Hai emulator cùng AVD thì báo không xác định được, không chọn bừa. → test ở Task C4.
4. **Density bị override, hoặc màn hình xoay ngang:** tọa độ dp sai thì mọi cú chạm lệch. → test ở Task C5 (override, xoay 90°, `DisplayGeometry.id` đổi khi xoay hoặc đổi density).
5. **Bàn phím hoặc dialog che element:** `tap_element` không được chạm vào vùng bị che. → test ở Task C8 (nút nằm dưới bàn phím cho `TapPoint::Covered`, kể cả khi dump liệt kê cửa sổ bàn phím trước cửa sổ app; dialog quyền cho `Tree::alert()` có giá trị).

---

### Task C1: Crate `ictl-android` và giao thức adb server

**Files:**
- Create: `crates/ictl-android/Cargo.toml`, `crates/ictl-android/src/lib.rs`, `crates/ictl-android/src/adb/mod.rs`, `crates/ictl-android/src/adb/devices.rs`
- Modify: `Cargo.toml` (members, workspace.dependencies), `.github/workflows/ci.yml:72` (thêm `ictl-android` vào vòng fmt)
- Test: `crates/ictl-android/src/adb/tests.rs`, `crates/ictl-android/tests/fixtures/adb/devices-l.txt`

**Interfaces:**
- Produces:
  - `pub struct Adb { addr: SocketAddr }`. `Adb::default()` = `127.0.0.1:5037`, `ANDROID_ADB_SERVER_PORT` nếu có. `Adb::new(addr)`.
  - `pub enum AdbError { NotRunning, Failed(String), Io(std::io::Error), Protocol(String) }` (thiserror). `NotRunning` khi connect bị từ chối.
  - `Adb::host(&self, cmd: &str) -> Result<String, AdbError>`: một request `host:` có trả lời dạng độ dài + dữ liệu.
  - `Adb::open(&self, serial: &str, service: &str) -> Result<AdbStream, AdbError>`: gửi `host:transport:<serial>`, rồi `service`; trả stream đã nhận `OKAY`. `AdbStream` cài `AsyncRead + AsyncWrite + Unpin + Send`.
  - `Adb::devices(&self) -> Result<Vec<Endpoint>, AdbError>` (`host:devices-l`).
  - `pub struct Endpoint { serial: String, state: EndpointState, transport_id: Option<u64>, model: Option<String>, usb: bool }`, `pub enum EndpointState { Device, Offline, Unauthorized, NoPermissions(String), Other(String) }`. `usb` = dòng có trường `usb:`.
  - `Adb::track_devices(&self) -> Result<DeviceTracker, AdbError>` (`host:track-devices-l`). `DeviceTracker::next(&mut self) -> Option<Result<Vec<Endpoint>, AdbError>>` (async); `None` khi server đóng kết nối.

- [ ] **Step 1: Viết test trước** với một server giả (`tokio::net::TcpListener` trên `127.0.0.1:0`) nói đúng khung adb: request = 4 ký tự hex độ dài + nội dung; trả lời `OKAY`, hoặc `FAIL` + 4 hex + thông báo.
  - `host_returns_payload`: `host("host:version")` ra `"0029"`.
  - `fail_is_reported_with_message`: server trả `FAIL` + `"device 'x' not found"`; lỗi là `AdbError::Failed("device 'x' not found")`.
  - `refused_connection_is_not_running`: cổng không ai nghe; lỗi là `NotRunning`.
  - `devices_l_parses_every_state`: đọc fixture `devices-l.txt` gồm 6 dòng: USB `device` có `usb:2-2`; `192.0.2.10:5555 device`; `emulator-5554 device`; `XYZ unauthorized`; `ABC offline`; `DEF no permissions (missing udev rules? user is in the plugdev group); see [http://developer.android.com/tools/device.html]`. Kỳ vọng: đủ 6 `Endpoint`; `usb` chỉ đúng ở dòng đầu; `NoPermissions` giữ nguyên phần sau.
  - `open_switches_transport_then_service`: server ghi lại hai request nhận được, đúng thứ tự `host:transport:S1` rồi `shell,v2,raw:echo hi`.
  - `track_devices_yields_each_update`: server đẩy hai khối liên tiếp; stream ra hai danh sách.
- [ ] **Step 2: Chạy** `cargo test -p ictl-android`. Kỳ vọng FAIL vì chưa có code.
- [ ] **Step 3: Cài.** Viết tay giao thức, không thêm crate.
- [ ] **Step 4: Chạy lại test**, rồi các lệnh bắt buộc. Kỳ vọng PASS. `Cargo.lock` chỉ thêm `ictl-android`.
- [ ] **Step 5: Commit** `feat(android): ictl-android crate speaks the adb server protocol`.

### Task C2: Shell v2 và exec

**Files:**
- Create: `crates/ictl-android/src/adb/shell.rs`
- Test: trong `crates/ictl-android/src/adb/tests.rs`

**Interfaces:**
- Consumes: `Adb::open` (C1).
- Produces:
  - `pub struct ShellOutput { stdout: Vec<u8>, stderr: Vec<u8>, code: i32 }`, kèm `ShellOutput::text(&self) -> String` (stdout lossy UTF-8, bỏ `\r`).
  - `Adb::shell(&self, serial: &str, cmd: &str, timeout: Duration) -> Result<ShellOutput, AdbError>`: service `shell,v2,raw:<cmd>`. Gói v2 = 1 byte id (1 stdout, 2 stderr, 3 exit) + u32 LE độ dài + dữ liệu.
  - `Adb::exec(&self, serial: &str, cmd: &str, timeout: Duration) -> Result<Vec<u8>, AdbError>`: service `exec:<cmd>`, đọc tới EOF (dùng cho `screencap -p`).
  - `Adb::getprop(&self, serial: &str, key: &str) -> Result<String, AdbError>`, và `Adb::getprops(&self, serial: &str) -> Result<BTreeMap<String, String>, AdbError>` (parse `getprop`, dạng `[k]: [v]`).
  - `Adb::shell_spawn(&self, serial: &str, cmd: &str) -> Result<ShellChild, AdbError>`: phiên chạy dài (cho `am instrument`). `ShellChild::wait(&mut self) -> Result<i32, AdbError>`, và `ShellChild::kill(self)` (đóng stream).
- [ ] **Step 1: Viết test trước** với server giả từ C1:
  - `shell_v2_splits_streams_and_exit_code`: gói stdout `"a\n"`, stderr `"b"`, exit 3. Kỳ vọng `stdout == b"a\n"`, `stderr == b"b"`, `code == 3`.
  - `shell_times_out`: server không gửi exit. `timeout = 100ms` (dùng `tokio::time::pause`); lỗi là `Io` với kind `TimedOut`.
  - `exec_reads_binary_to_eof`: 3 byte `0x89 0x50 0x4e` rồi đóng stream.
  - `getprops_parses_brackets`: fixture `getprop.txt` lấy từ emulator thật (Step 2), có `[ro.boot.qemu.avd_name]: [Pixel_9a-automation]`.
- [ ] **Step 2: Lấy fixture** `crates/ictl-android/tests/fixtures/adb/getprop-emulator.txt` bằng `adb -s emulator-5554 shell getprop`. Xóa các dòng có `wifi`, `ssid`, `account`, hay giá trị trông giống email.
- [ ] **Step 3: Cài**, chạy test và các lệnh bắt buộc. Kỳ vọng PASS.
- [ ] **Step 4: Commit** `feat(android): shell v2, exec and getprop over the adb server`.

### Task C3: Đẩy file (`sync:`) và cài APK

**Files:**
- Create: `crates/ictl-android/src/adb/sync.rs`
- Test: trong `crates/ictl-android/src/adb/tests.rs`

**Interfaces:**
- Consumes: `Adb::open`, `Adb::shell` (C1, C2).
- Produces:
  - `Adb::push(&self, serial: &str, local: &Path, remote: &str, mode: u32) -> Result<(), AdbError>`: `sync:`, `SEND` `<remote>,<mode>`, chia `DATA` tối đa 64 KiB, `DONE` + mtime, chờ `OKAY` (gặp `FAIL` thì trả `Failed(msg)`).
  - `Adb::install(&self, serial: &str, apk: &Path) -> Result<(), AdbError>`: đẩy lên `/data/local/tmp/ictl-<file name>`, chạy `pm install -r -g <path>`, xóa file tạm dù cài được hay không. Output không chứa `Success` thì trả `Failed(<output nguyên văn>)`, vì `doctor` của Samsung (Auto Blocker) sẽ cần chữ này.
- [ ] **Step 1: Viết test trước:**
  - `push_sends_chunks_and_done`: file 150 000 byte. Server giả kiểm tra `SEND`, 3 khối `DATA` (65536, 65536, 18928), `DONE`, rồi trả `OKAY`.
  - `push_failure_carries_device_message`: server trả `FAIL` + `"read-only file system"`.
  - `install_reports_pm_output_verbatim`: shell giả trả `Failure [INSTALL_FAILED_USER_RESTRICTED]`; lỗi chứa đúng chuỗi đó, và đã có lệnh `rm` chạy sau.
- [ ] **Step 2: Cài**, chạy test và các lệnh bắt buộc. Kỳ vọng PASS.
- [ ] **Step 3: Kiểm trên emulator:** viết test `#[ignore]` tên `install_on_emulator`. Test này cài APK test của U2 (tải ở C7, hoặc dùng file có sẵn trong `tests/android-spike/out/` nếu còn), đọc biến môi trường `ICTL_ANDROID_SERIAL`. Chạy `ICTL_ANDROID_SERIAL=emulator-5554 cargo test -p ictl-android -- --ignored install_on_emulator`. Kỳ vọng PASS.
- [ ] **Step 4: Commit** `feat(android): push files and install APKs over sync`.

### Task C4: Danh tính thiết bị

**Files:**
- Create: `crates/ictl-android/src/identity.rs`
- Test: trong cùng file (`mod tests`)

**Interfaces:**
- Consumes: `Endpoint` (C1), `Adb::getprops` (C2).
- Produces:
  - `pub enum DeviceId { Real(String), Emulator(String) }`, kèm `Display`. `Real` hiện thành serialno; `Emulator` hiện thành `emulator:<avd>`. `DeviceId::parse(&str) -> Option<DeviceId>` là hàm ngược.
  - `pub fn device_id(props: &BTreeMap<String, String>, serial: &str) -> Result<DeviceId, String>`: serial bắt đầu bằng `emulator-`, hoặc có `ro.boot.qemu.avd_name`, thì là `Emulator(avd)`; còn lại là `Real(ro.serialno)`. Thiếu giá trị cần dùng thì trả lỗi song ngữ, không đoán.
  - `pub struct Device { id: DeviceId, endpoints: Vec<Endpoint> }`, và `pub fn group(found: Vec<(Endpoint, Result<DeviceId, String>)>) -> (Vec<Device>, Vec<String>)`. Hàm này gộp các endpoint cùng id; endpoint USB đứng đầu (giống `merge_endpoints` của iOS). Hai endpoint emulator cùng `Emulator(avd)` thì bỏ cả hai và trả một cảnh báo song ngữ "hai emulator cùng chạy AVD <avd>, không xác định được thiết bị nào" vào vector thứ hai.
  - `pub fn lease_file_name(id: &DeviceId) -> String`: chữ, số và `-` giữ nguyên, ký tự khác thành `-`, rồi nối `-` + 12 ký tự hex đầu của SHA-256 của `id.to_string()`.
- [ ] **Step 1: Viết test trước:**
  - `real_device_is_serialno_over_any_transport`: cùng props `ro.serialno=0A1B2C3D4E5F` với serial `0A1B2C3D4E5F` và `192.0.2.10:5555` cho cùng `Real("0A1B2C3D4E5F")`.
  - `emulators_are_named_by_avd_not_serialno`: hai props cùng `ro.serialno=EMULATOR35X6X11X0`, AVD khác nhau, cho hai id khác nhau.
  - `swapped_ports_keep_ids`: `emulator-5556`/AVD A và `emulator-5558`/AVD B, rồi đổi chỗ cổng. Id đi theo AVD.
  - `same_avd_twice_is_ambiguous`: kết quả không có thiết bị nào, có 1 cảnh báo.
  - `usb_endpoint_first`: Wi-Fi rồi USB cho `endpoints[0].usb == true`.
  - `lease_names_are_safe_and_distinct`: `emulator:Pixel_9a` và `emulator:pixel-9a` cho hai tên khác nhau, chỉ gồm `[A-Za-z0-9-]`.
  - `missing_serialno_is_an_error`.
- [ ] **Step 2: Cài**, chạy test và các lệnh bắt buộc. Kỳ vọng PASS.
- [ ] **Step 3: Commit** `feat(android): device identity by serialno and AVD name`.

### Task C5: Màn hình và tọa độ dp

**Files:**
- Create: `crates/ictl-android/src/display.rs`
- Test: trong cùng file, cùng fixtures `crates/ictl-android/tests/fixtures/display/{emulator,pixel}-{wm-size,wm-density,dumpsys-display}.txt`

**Interfaces:**
- Produces:
  - `pub struct Display { px: (u32, u32), density: u32, rotation: u16 }`. `px` là kích thước **theo hướng hiện tại**; `rotation` là 0, 90, 180 hoặc 270.
  - `Display::parse(wm_size: &str, wm_density: &str, rotation: u16) -> Result<Display, String>`. Dùng `Override size`/`Override density` nếu có, không thì `Physical`. `wm size` cho kích thước portrait; khi `rotation` là 90 hoặc 270 thì đổi chỗ hai chiều.
  - `pub fn parse_rotation(dumpsys_display: &str) -> Option<u16>`: đọc khóa xoay có trong fixture của cả hai máy (lấy từ `dumpsys display`, ví dụ `mCurrentOrientation=` hoặc `orientation=`). Không đọc được thì trả `None`; khi đó daemon báo lỗi, không coi là 0.
  - `Display::scale(&self) -> f64` (= density / 160); `to_dp(&self, px: (f64, f64)) -> (f64, f64)`; `to_px(&self, dp: (f64, f64)) -> (f64, f64)`; `screen(&self) -> ictl_types::ScreenSize` (theo dp).
  - `Display::geometry(&self) -> ictl_types::DisplayGeometry`. `id` = `"<w>x<h>@<density>r<rotation>"`, nên `id` đổi khi xoay hoặc đổi density. Các trường khác lấy theo `DisplayGeometry` có sẵn (đọc `crates/ictl-types/src/lib.rs:63`).
- [ ] **Step 1: Lấy fixtures** từ `emulator-5554` và Pixel (`0A1B2C3D4E5F`), mỗi máy hai lần: dọc, và ngang. Xoay bằng `settings put system accelerometer_rotation 0; settings put system user_rotation 1`; khôi phục giá trị cũ khi xong.
- [ ] **Step 2: Viết test trước:**
  - `pixel_portrait`: fixture Pixel dọc cho `screen()` bằng px / (density / 160), làm tròn tới 0.01 khi so.
  - `override_density_wins`: `Physical density: 420`, `Override density: 480` cho scale 3.0.
  - `landscape_swaps_dimensions`: `wm size` 1080x2400, rotation 90 cho `px == (2400, 1080)`.
  - `round_trip`: `to_px(to_dp(p)) ≈ p`.
  - `geometry_id_changes_with_rotation_and_density`.
  - `rotation_is_parsed_from_both_devices`: cả 4 fixture `dumpsys display` đều cho `Some` đúng giá trị.
- [ ] **Step 3: Cài**, chạy test và các lệnh bắt buộc. Kỳ vọng PASS.
- [ ] **Step 4: Commit** `feat(android): display size, density and rotation in dp`.

### Task C6: HTTP/1.1 tối thiểu và client UiAutomator2

**Files:**
- Create: `crates/ictl-android/src/http.rs`, `crates/ictl-android/src/u2.rs`
- Test: `crates/ictl-android/src/u2/tests.rs` (hoặc `mod tests`), fixture `crates/ictl-android/tests/fixtures/u2/{status,session,source-settings}.json`

**Interfaces:**
- Consumes: `Adb::open(serial, "tcp:6790")` (C1).
- Produces:
  - `http::request(stream, method, path, body: Option<&serde_json::Value>, timeout) -> Result<(u16, Vec<u8>), HttpError>`. Header `Connection: close`. Nhận cả `Content-Length` lẫn `Transfer-Encoding: chunked`.
  - `pub enum HttpError { Connect(String), NotSent(String), Sent(String) }`. `NotSent` = lỗi trước khi ghi xong request. `Sent` = request đã ghi xong, rồi timeout hoặc mất kết nối.
  - `pub struct U2Client`: `U2Client::new(adb: Adb, serial: String)`. Mỗi request mở một stream `tcp:6790` mới.
  - Method:
    - `status() -> Result<bool, U2Error>` (`ready`)
    - `new_session() -> Result<(), U2Error>` (body ở spike mục 5; giữ `sessionId` bên trong)
    - `settings(&serde_json::Value) -> Result<(), U2Error>`
    - `source(timeout) -> Result<String, U2Error>`
    - `screenshot() -> Result<Vec<u8>, U2Error>` (giải base64 ra PNG)
    - `tap(x_px, y_px) -> Result<(), U2Error>` (W3C actions: `pointerMove`, `pointerDown`, `pause 50`, `pointerUp`, loại `touch`)
    - `swipe(from_px, to_px, ms: u64) -> Result<(), U2Error>`
    - `device_info() -> Result<serde_json::Value, U2Error>`
  - Sau `new_session`, client gọi `settings` với `{"waitForIdleTimeout":0,"waitForSelectorTimeout":0,"enableMultiWindows":true}`.
  - `pub enum U2Error { Agent { status: u16, message: String }, Transport(HttpError), NoSession }`, cộng `U2Error::delivery(&self) -> Delivery`:
    - `Transport(NotSent | Connect)` → `NotSent`
    - `Transport(Sent)` → `Sent`
    - `Agent` → `Unknown`
  - **Không có retry ở bất kỳ đâu trong client.**
- [ ] **Step 1: Viết test trước** với một stream giả (`tokio::io::duplex`):
  - `content_length_and_chunked`: hai dạng body đều đọc đúng.
  - `timeout_after_write_is_sent`: server đọc hết request rồi im lặng. Lỗi `Sent`; `delivery() == Delivery::Sent`.
  - `refused_before_write_is_not_sent`: không mở được stream. `delivery() == Delivery::NotSent`.
  - `tap_writes_one_actions_request`: server giả đếm request: đúng 1 `POST /session/<id>/actions`, body có `pointerDown` và `pointerUp`.
  - `session_settings_sent_once`: sau `new_session` có đúng 1 `POST …/appium/settings` với ba khóa trên.
  - `agent_500_keeps_message`: body `{"value":{"error":"unknown error","message":"Timed out waiting for the root AccessibilityNodeInfo"}}` cho `U2Error::Agent { status: 500, message }` chứa chữ "root AccessibilityNodeInfo".
- [ ] **Step 2: Cài**, chạy test và các lệnh bắt buộc. Kỳ vọng PASS.
- [ ] **Step 3: Commit** `feat(android): UiAutomator2 client over an adb tcp stream`.

### Task C7: Agent: APK, khởi động, kiểm tra sống

**Files:**
- Create: `crates/ictl-android/src/agent.rs`
- Test: trong cùng file, và một test `#[ignore]` trên thiết bị

**Interfaces:**
- Consumes: `Adb::install`, `Adb::shell`, `Adb::shell_spawn` (C2, C3), `U2Client` (C6).
- Produces:
  - `pub const AGENT_VERSION: &str = "10.6.6"`, `pub const SERVER_APK_SHA256`, `pub const TEST_APK_SHA256` (giá trị ở Global Constraints), `pub const SERVER_PACKAGE = "io.appium.uiautomator2.server"`, `pub const TEST_PACKAGE = "io.appium.uiautomator2.server.test"`.
  - `pub fn verify_apk(path: &Path, sha256_hex: &str) -> Result<(), String>`.
  - `pub async fn installed_version(adb: &Adb, serial: &str) -> Result<Option<String>, AdbError>` (đọc `dumpsys package <SERVER_PACKAGE>`, dòng `versionName=`).
  - `pub async fn ensure_installed(adb: &Adb, serial: &str, server_apk: &Path, test_apk: &Path) -> Result<bool, String>`: cài khi phiên bản trên máy khác `AGENT_VERSION`, kiểm SHA trước khi cài. Trả `true` nếu có cài.
  - `pub async fn start(adb: &Adb, serial: &str) -> Result<ShellChild, AdbError>`: `am force-stop` cả hai package, rồi `shell_spawn("am instrument -w -e disableAnalytics true io.appium.uiautomator2.server.test/androidx.test.runner.AndroidJUnitRunner")`.
  - `pub async fn wait_ready(client: &U2Client, max: Duration) -> Result<Duration, U2Error>`: poll `status()` mỗi 200 ms.
  - `pub async fn alive(client: &U2Client) -> bool`: `status()` ready **và** `source(Duration::from_secs(5))` chứa `<hierarchy`.
  - Tải APK **không** thuộc crate này. Test và example nhận đường dẫn qua biến môi trường `ICTL_U2_SERVER_APK` / `ICTL_U2_TEST_APK`. Bundle và ký lại là việc của giai đoạn 3–4.
- [ ] **Step 1: Viết test trước** (U2 giả trên stream duplex):
  - `zombie_is_not_alive`: `status` ready, `source` trả 500. Kết quả `false`.
  - `hung_source_is_not_alive`: `source` không trả lời. Với `tokio::time::pause`, `alive` trả `false` sau 5 s.
  - `healthy_is_alive`.
  - `wrong_sha_is_refused_before_install`: dùng `tempfile`; không có lệnh `pm install` nào được gửi.
- [ ] **Step 2: Cài**, chạy test và các lệnh bắt buộc. Kỳ vọng PASS.
- [ ] **Step 3: Test thiết bị `#[ignore]`** tên `agent_starts_and_reads_on_device`: `ensure_installed`, `start`, `wait_ready(30s)`, `alive == true`. Chạy trên `emulator-5554` và Pixel. Kỳ vọng PASS. Ghi thời gian sẵn sàng vào report của task.
- [ ] **Step 4: Commit** `feat(android): agent install, start and a liveness check that reads the UI`.

### Task C8: Ánh xạ cây uiautomator sang `ictl_ui`

**Files:**
- Create: `crates/ictl-android/src/tree.rs`
- Test: `crates/ictl-android/tests/tree.rs`, fixtures `crates/ictl-android/tests/fixtures/tree/*.xml`

**Interfaces:**
- Consumes: `Display` (C5), `ictl_ui::{Source, Node, Rect, Tree, View, Rotation}`.
- Produces:
  - `pub struct MapCtx<'a> { display: &'a Display, ime_package: Option<&'a str>, dialog_packages: &'a [String] }`
  - `pub fn to_source(xml: &str, ctx: &MapCtx) -> Result<ictl_ui::Source, String>`
  - `pub fn to_tree(xml: &str, ctx: &MapCtx) -> Result<ictl_ui::Tree, String>` = `Tree::of(&to_source(..)?, View { screen: display.screen(), rotation: Some(Rotation::Portrait) })`. Android đã cho tọa độ theo hướng hiện tại, nên `Portrait` là phép đồng nhất.
  - `pub struct AndroidNode { class, package, resource_id, text, content_desc, bounds_px, clickable, scrollable, checkable, checked, selected, password, focused, children }`, `pub fn parse_hierarchy(xml) -> Result<Vec<AndroidNode>, String>`. Dùng `quick-xml`. Mỗi gốc là một cửa sổ khi `enableMultiWindows` bật.

Quy tắc ánh xạ:
- Trường của node theo spec 5.6:
  - `label`: `content-desc`, rỗng thì `text`.
  - `name`: `resource-id` bỏ tiền tố `<package>:id/`.
  - `value`: `text` với ô nhập; `1`/`0` với node `checkable`.
  - `frame`: bounds đổi sang dp.
- `kind`: theo bảng ở spec 5.6. Giữ `class` gốc trong `AndroidNode`.
- Gốc: thêm một node `Application` bao các cửa sổ. Mỗi cửa sổ thành một node `Window` có frame bằng bounds của nó.
- Bỏ hẳn các cửa sổ và node của `com.android.systemui` (status bar, navigation bar). Riêng cửa sổ là dialog hệ thống của SystemUI thì giữ.
- Đặt kind cho cửa sổ (trừ cửa sổ app chính):
  - package là `ime_package` → `Keyboard`;
  - package nằm trong `dialog_packages`, hoặc cây có `android:id/alertTitle` hay `android:id/button1` → `Alert`;
  - cửa sổ khác không phủ toàn màn hình → `Popover`.
- **Thứ tự cửa sổ:** `tap_point` coi node đứng sau trong cây là nằm trên. UiAutomator2 không bảo đảm xếp cửa sổ theo thứ tự đè, nên bộ ánh xạ tự sắp các cửa sổ trước khi dựng `Source`: cửa sổ app (không có kind riêng) → `Popover` → `Alert` → `Keyboard`. Trong cùng một hạng, giữ thứ tự gốc (sort ổn định). Không dựa vào thứ tự của dump.
- Node `scrollable=true` → `ScrollView`, trừ khi class đã cho kind khác: `WebView` vẫn là `WebView`.
- [ ] **Step 1: Lấy fixtures** bằng U2 `source` với `enableMultiWindows=true`, trên emulator và Pixel. Mỗi file theo dõi kèm một file `.json` ghi `{display, ime_package}` lúc chụp.
  - `settings-home.xml`: trang chính Settings.
  - `settings-list-scrolled.xml`: danh sách đã cuộn.
  - `keyboard-up.xml`: một ô nhập đang focus, bàn phím hiện.
  - `permission-dialog.xml`: dialog quyền thật; trên emulator, gọi `pm revoke` rồi mở một app cần quyền.
  - `app-alert.xml`: AlertDialog của app; ví dụ Settings, hộp thoại "Reset options".
  - `chrome-page.xml`: trang `tests/android-spike` có `Target`.
  - Một màn hình Compose nếu Settings trên API 36 có.

  Làm sạch dữ liệu cá nhân theo Global Constraints.
- [ ] **Step 2: Viết test trước:**
  - `systemui_bars_are_dropped`: không element nào có package `com.android.systemui` trên `settings-home`.
  - `kinds_are_normalized`: `TextView` → `StaticText`, `EditText` → `TextField`, `Switch` → `Switch` với `value` `1`/`0`, `RecyclerView` → `ScrollView`.
  - `frames_are_dp`: một node bounds `[0,210][1080,378]` với scale 2.625 cho frame `(0, 80, 411.43, 64)` (sai số 0.01).
  - `button_under_keyboard_is_covered`: trên `keyboard-up`, một element nằm hẳn dưới vùng bàn phím cho `TapPoint::Covered`.
  - `keyboard_listed_first_still_covers`: tạo `keyboard-first.xml` từ `keyboard-up.xml` bằng cách chuyển cửa sổ bàn phím lên trước cửa sổ app trong dump. Cùng element đó vẫn cho `TapPoint::Covered`, và trong `Source` cửa sổ `Keyboard` đứng sau cửa sổ app.
  - `permission_dialog_is_an_alert`: `tree.alert().is_some()`, và `ictl_behavior::notes::alert_note(&tree)` không rỗng.
  - `chrome_target_is_found`: `ictl_ui::find(&tree.elements, "Target")` có 1 phần tử.
  - `elements_have_text`: mọi element đều có ít nhất một trong `label`/`name`/`value`.
- [ ] **Step 3: Cài**, chạy test và các lệnh bắt buộc. Kỳ vọng PASS.
- [ ] **Step 4: Commit** `feat(android): map uiautomator trees onto ictl-ui elements`.

### Task C9: Trạng thái hệ thống và `OemProfile`

**Files:**
- Create: `crates/ictl-android/src/system.rs`, `crates/ictl-android/src/oem.rs`, `crates/ictl-android/oem/profiles.json`
- Test: trong từng file, fixtures `crates/ictl-android/tests/fixtures/system/*.txt`

**Interfaces:**
- Consumes: `Adb::getprops` (C2).
- Produces:
  - `pub enum LockState { Locked, Unlocked, Uncertain }`, và `pub fn lock_state(dumpsys_window: &str) -> LockState`. Đọc `isKeyguardShowing=` và `mDreamingLockscreen=`. Hai khóa mâu thuẫn, hoặc không có khóa nào, thì `Uncertain`.
  - `pub fn focused_package(dumpsys_window: &str) -> Option<String>`, đọc từ `mCurrentFocus=` (rơi về `mFocusedApp=`).
  - `pub fn default_ime(settings_output: &str) -> Option<String>` (từ `settings get secure default_input_method`, lấy phần trước `/`).
  - `pub struct OemProfile` (serde), với các trường: `name`, `verified: bool`, `dialog_packages`, `install_confirm_packages`, `launcher_packages`, `keyguard_packages`, `doctor: Vec<DoctorCheck { id, title_zh, title_en, hint_zh, hint_en }>`, `battery_settings: Vec<String>`.
  - `pub fn profiles() -> &'static [OemProfile]`: nạp `profiles.json` một lần bằng `include_str!`.
  - `pub fn detect(props: &BTreeMap<String, String>) -> &'static OemProfile`, theo spec 5.16:
    - có `ro.build.version.oneui` → `samsung`
    - có `ro.miui.ui.version.name` hoặc `ro.mi.os.version.name` → `xiaomi`
    - có `ro.build.version.opporom` → `oppo`
    - có `ro.vivo.os.version` → `vivo`
    - `ro.product.manufacturer == "Google"` → `google`
    - còn lại → `generic`
  - Dữ liệu ban đầu:
    - `generic` và `google`: `verified: true`. `dialog_packages` gồm `com.android.permissioncontroller`, `com.google.android.permissioncontroller`, `android`.
    - `samsung`: `verified: false` cho tới giai đoạn 4. Có các mục `doctor` `auto_blocker` và `never_sleeping_apps` (spec 5.12).
    - `xiaomi`: thêm `com.lbe.security.miui`. `oppo`: thêm `com.coloros.securitypermission`. `vivo`: theo tài liệu công khai. Cả ba `verified: false`.
- [ ] **Step 1: Lấy fixtures** `dumpsys window` (hoặc `dumpsys window policy`, theo khóa có trên máy) cho ba trạng thái: Pixel khóa, Pixel mở, emulator mở. Lấy thêm `getprop` của Pixel, đã làm sạch.
- [ ] **Step 2: Viết test trước:**
  - `lock_states_from_fixtures`
  - `contradiction_is_uncertain`
  - `focused_package_from_fixture`: kỳ vọng `com.android.settings` khi Settings ở trên.
  - `detect_pixel_is_google`, `detect_by_each_marker` (một map props cho mỗi hãng), `unknown_is_generic`
  - `profiles_json_is_valid_and_unique`: tên không trùng, mọi profile có đủ chữ song ngữ trong `doctor`.
- [ ] **Step 3: Cài**, chạy test và các lệnh bắt buộc. Kỳ vọng PASS.
- [ ] **Step 4: Commit** `feat(android): lock and focus parsing, OEM profiles as data`.

### Task C10: Trait `Surface` và `Surface` giả

**Files:**
- Create: `crates/ictl-behavior/src/surface.rs`, `crates/ictl-behavior/src/fake.rs` (sau feature `fake`)
- Modify: `crates/ictl-behavior/src/lib.rs`, `crates/ictl-behavior/Cargo.toml` (`[features] fake = []`; dev-dependency `tokio` có `test-util`)

**Interfaces:**
- Produces:
  - `pub struct Failure { pub message: String, pub action: Option<ictl_protocol::ActionFailure> }`, cộng các hàm dựng:
    - `Failure::msg(m)`: không có `action`
    - `Failure::preflight(m)`: `NotSent` + `Preflight`
    - `Failure::action(delivery, stage, m)`
    - `Failure::readback(m)`: `Sent` + `Readback`, như `Error::readback` của iOS
  - `pub struct LockCheck { pub locked: bool, pub uncertain: bool }`.
  - Trait `Surface`. Mọi method trả `impl Future<Output = Result<_, Failure>> + Send`, không dùng `async fn` trong trait public, để clippy không cảnh báo và future gửi được giữa các thread:
    - `screen(&mut self) -> ScreenSize` (dp)
    - `tree(&mut self) -> ictl_ui::Tree` (một lần đọc mới)
    - `screenshot_png(&mut self) -> Vec<u8>`
    - `tap(&mut self, at: (f64, f64)) -> ()`
    - `swipe(&mut self, from: (f64, f64), to: (f64, f64), secs: f64) -> ()`
    - `lock_state(&mut self) -> LockCheck`

    `long_press`, `type_text`, `key` và `foreground_app` thêm ở giai đoạn 3, khi có tool dùng.
  - `pub struct Caches { pub seen: settle::Seen, pub before_action: Option<settle::Seen>, pub repeats: settle::Repeats, pub elements: Option<(Instant, Tree)> }` (Default). Đây là bản Android của các trường trong `SessionCaches` iOS mà các vòng lặp dùng.
  - `fake::FakeSurface`: bản giả theo kịch bản, với:
    - một hàng các `Tree` (đọc hết thì lặp cây cuối) và một hàng ảnh PNG;
    - các lỗi chèn được cho lần gọi thứ n của mỗi method;
    - nhật ký mọi lần gọi `tap` và `swipe`.
- [ ] **Step 1: Viết test trước** `fake_replays_and_logs`: hai cây, đọc 3 lần, ra cây 1, cây 2, cây 2. Một lần `tap` được ghi lại. Lỗi chèn ở lần `tap` thứ 2 được trả đúng.
- [ ] **Step 2: Cài**, chạy test và các lệnh bắt buộc. Kỳ vọng PASS. `check_behavior_sync.py --strict` vẫn exit 0, vì không đụng mục nào đã copy.
- [ ] **Step 3: Commit** `feat(behavior): Surface trait, Failure, session caches and a scripted fake`.

### Task C11: Vòng lặp `settle` và `list_elements`

**Files:**
- Create: `crates/ictl-behavior/src/run/mod.rs`, `crates/ictl-behavior/src/run/observe.rs`
- Test: `crates/ictl-behavior/src/run/tests.rs`

**Interfaces:**
- Consumes: `Surface`, `Caches`, `Failure` (C10); các hàm đã copy trong `settle`, `notes`.
- Produces:
  - `pub async fn settle<S: Surface>(s: &mut S, c: &mut Caches, max: Duration) -> Result<String, Failure>`.
    - Port đường WDA của `Daemon::settle` (`ictl-daemon/src/tools/observe.rs:128`), kèm `poll_stable` (`:605`), `settle_visually` không dùng feed (`:256`), `motion_note` không dùng feed (`:312`) và `change_note` (`:232`).
    - Bỏ nhánh Native, HID và feed.
    - Sau khi settle, ghi `c.seen.saw_tree` và `c.elements`.
  - `pub async fn tree<S: Surface>(s: &mut S, c: &mut Caches, max_age: Duration) -> Result<Tree, Failure>`: dùng `c.elements` nếu còn mới hơn `max_age`, như `Daemon::tree`.
  - `pub async fn list_elements<S: Surface>(s: &mut S, c: &mut Caches, filter: &str, limit: usize, max_age: Duration) -> Result<(String, ictl_protocol::Data), Failure>`: port `observe.rs:56`. Bỏ phần khóa máy và `ensure_unlocked`; giai đoạn 3 xử lý ở daemon. Ghi chú snapshot chỉ dùng `incomplete_note`.
  - Mỗi hàm port có doc comment ghi file và dòng iOS gốc, kèm commit `46b36f6`, để người sau so lại.
- [ ] **Step 1: Viết test trước** (`FakeSurface`, `tokio::time::pause`, `ictl_l10n::with_lang(Lang::En, …)` như test khóa chữ ở B3):
  - `two_equal_reads_settle`: cây A, A với ≥ 12 element. Kết quả bắt đầu bằng chữ settle của iOS. Mở `poll_stable` để lấy chuỗi tiếng Anh nguyên văn; chép vào test làm literal.
  - `few_elements_fall_back_to_pictures`: cây 3 element, hai PNG giống nhau. Kết quả chứa "Picture still".
  - `moving_picture_times_out`: PNG luôn khác nhau, `max = 1s`. Kết quả là chuỗi "The picture kept moving for 1.0 s, returning the last state".
  - `alert_note_is_appended`: cây có `Alert`; kết quả kết thúc bằng `alert_note(&tree)`.
  - `change_note_after_action`: đặt `c.before_action` rồi settle trên một cây khác. Kết quả chứa `change_text(Change::…)` tương ứng.
  - `list_elements_truncates_with_more_line`: 30 element, `limit = 10`. Có dòng "…20 more not listed, narrow it down with filter". `Data::Elements.truncated == Some(true)`.
  - `list_elements_empty_uses_no_elements_text`.
- [ ] **Step 2: Cài**, chạy test và các lệnh bắt buộc. Kỳ vọng PASS.
- [ ] **Step 3: Commit** `feat(behavior): generic settle and list_elements ported from the WDA path`.

### Task C12: Vòng lặp `wait_for` và `tap_element`

**Files:**
- Create: `crates/ictl-behavior/src/run/wait.rs`, `crates/ictl-behavior/src/run/tap.rs`
- Test: `crates/ictl-behavior/src/run/tests.rs`

**Interfaces:**
- Consumes: C10, C11 (`run::tree`, `run::settle`); các hàm copy trong `wait`, `target`, `selector`, `notes`.
- Produces:
  - `pub async fn wait_for<S: Surface>(s: &mut S, text: &str, selector: &ElementSelector, timeout: Duration, disappeared: bool, may_continue: &mut dyn FnMut() -> bool) -> Result<String, Failure>`.
    - Port đường WDA của `observe.rs:362`: đọc 300 ms một lần.
    - Khi chờ biến mất, hỏi `s.lock_state()`: `locked` → `wait_locked()`; `uncertain` hoặc lỗi → `Waited::Covered`.
  - `pub struct TapTarget<'a> { pub text: &'a str, pub index: usize, pub max_age: Duration, pub scroll: Option<ictl_protocol::ScrollSearch>, pub selector: &'a ElementSelector }` (giống `input/search.rs:104`).
  - `pub async fn tap_element<S: Surface>(s: &mut S, c: &mut Caches, target: TapTarget<'_>, may_continue: &mut dyn FnMut() -> bool) -> Result<(String, bool), Failure>`.
    - Port đường WDA của `input/search.rs:171`, gồm tìm bằng cách cuộn (`search_scroll_with`, `:128`), `target_at_rest` (bản copy, có sẵn), kiểm tra lệch ngữ cảnh (`check_tap_target_context`, `:436`) và chọn điểm qua `Tree::tap_point`.
    - Bỏ `known_target` (cờ `IPHONE_CONTROL_TAP_KNOWN`) và mọi nhánh Native.
    - Trước khi chạm, ghi `c.before_action` (như iOS).
- [ ] **Step 1: Viết test trước:**
  - `wait_appears_after_two_reads`, `wait_timeout_says_why` (dùng `wait_timeout` của bản copy), `wait_disappear_on_locked_screen_is_refused`, `wait_interrupted_when_paused` (`may_continue` trả `false`).
  - `taps_center_of_visible_match`: đúng 1 lần `tap` ở `center` của element.
  - `covered_target_taps_nothing`: element bị bàn phím che hẳn. Không có `tap`; giá trị `bool` trả về là `true`, nghĩa là tapped nothing (đối chiếu ý nghĩa của giá trị này ở iOS).
  - `scrolls_to_find_then_taps`: lần đọc đầu không có, sau 2 lần `swipe` thì có. Nhật ký là `swipe`, `swipe`, `tap`.
  - **`sent_tap_failure_is_not_retried`**: lần `tap` đầu lỗi `Failure::action(Delivery::Sent, FailureStage::Reply, ..)`. Kết quả là `Err` mang `Delivery::Sent`, và nhật ký có đúng **1** lần `tap` (Review Focus 1).
  - `index_out_of_range_message_matches_ios`: chép chuỗi tiếng Anh nguyên văn từ `search.rs`.
- [ ] **Step 2: Cài**, chạy test và các lệnh bắt buộc. Kỳ vọng PASS.
- [ ] **Step 3: Commit** `feat(behavior): generic wait_for and tap_element ported from the WDA path`.

### Task C13: Vòng lặp `scroll_collect`

**Files:**
- Create: `crates/ictl-behavior/src/run/scroll.rs`
- Test: `crates/ictl-behavior/src/run/tests.rs`

**Interfaces:**
- Consumes: C10, C11; các hàm copy trong `scroll`.
- Produces: `pub async fn scroll_collect<S: Surface>(s: &mut S, c: &mut Caches, scan: &ictl_protocol::ScrollCollect, may_continue: impl FnMut() -> bool) -> Result<(String, ictl_protocol::Data), Failure>`. Port toàn bộ `ictl-daemon/src/tools/scroll.rs:8`, bỏ `ensure_unlocked`. Lỗi `x` ngoài màn hình là `Failure::preflight` với chuỗi nguyên văn.
- [ ] **Step 1: Viết test trước:**
  - `collects_until_end`: 3 trang có hàng chồng nhau, trang cuối lặp lại. Có hàng mới của từng trang, không trùng; lý do dừng là `End`.
  - `stops_at_until_match`
  - `stops_at_max_scrolls`
  - `x_outside_screen_is_preflight` (chuỗi nguyên văn)
  - `interrupted_when_paused`
- [ ] **Step 2: Cài**, chạy test và các lệnh bắt buộc. Kỳ vọng PASS.
- [ ] **Step 3: Commit** `feat(behavior): generic scroll_collect ported from the WDA path`.

### Task C14: `AndroidSurface` và chạy thử trên thiết bị

**Files:**
- Create: `crates/ictl-android/src/surface.rs`, `crates/ictl-android/examples/probe.rs`
- Modify: `crates/ictl-android/Cargo.toml` (thêm `ictl-behavior`), `crates/ictl-android/src/lib.rs`
- Modify: `CONTRIBUTING.md` (một đoạn ngắn: chạy test thiết bị `#[ignore]` và `probe` như thế nào)

**Interfaces:**
- Consumes: C1–C9, C10.
- Produces:
  - `pub struct AndroidSurface { adb: Adb, serial: String, client: U2Client, display: Display, ime: Option<String>, profile: &'static OemProfile }`, cộng `AndroidSurface::connect(adb, serial) -> Result<AndroidSurface, String>`. Hàm này đọc props, `Display`, IME, profile, và tạo session U2. Nó **không** khởi động agent: việc đó do người gọi làm qua `agent::start`.
  - `impl ictl_behavior::Surface for AndroidSurface`:
    - `screen`: `display.screen()`
    - `tree`: `client.source`, rồi `tree::to_tree`
    - `screenshot_png`: `client.screenshot`
    - `tap` và `swipe`: đổi dp sang px, rồi gọi client
    - `lock_state`: `dumpsys window`, rồi `system::lock_state`
  - Lỗi U2 đổi thành `Failure::action(e.delivery(), stage, msg)`; `stage` là `Connect` khi `NotSent`, `Reply` khi `Sent` hoặc `Agent`. Đọc cây lỗi thì dùng `Failure::msg`.
  - `examples/probe.rs`: `--serial S [--tap TEXT]`. Ví dụ chạy: in id, profile, display; `ensure_installed`, `start`, `wait_ready`; `run::list_elements("", 30, 0)`; nếu có `--tap` thì `run::tap_element`, rồi `run::settle(3s)`, in kết quả từng bước và thời gian.
- [ ] **Step 1: Viết test trước** (trên stream giả, không cần thiết bị): `tap_converts_dp_to_px`. Display scale 2.625, `tap((100, 200))` gửi `pointerMove` tại `(262, 525)`, làm tròn như bản iOS làm với HID: gần nhất. *(Đã thay bằng ruling R7: làm tròn bằng `f64::round` như `to_hid` của iOS, 262,5 thành 263, nên kỳ vọng là `(263, 525)`.)*
- [ ] **Step 2: Cài**, chạy test và các lệnh bắt buộc. Kỳ vọng PASS.
- [ ] **Step 3: Chạy `probe` trên emulator và Pixel** (máy mở khóa). Mở Settings trước:

  ```bash
  ICTL_U2_SERVER_APK=… ICTL_U2_TEST_APK=… cargo run -p ictl-android --example probe -- --serial emulator-5554 --tap "Network & internet"
  ICTL_U2_SERVER_APK=… ICTL_U2_TEST_APK=… cargo run -p ictl-android --example probe -- --serial 0A1B2C3D4E5F --tap "Network & internet"
  ```

  Kỳ vọng:
  - Danh sách element có "Network & internet".
  - Sau khi chạm, màn hình là trang Network; `settle` trả chữ settle của iOS.
  - Thời gian `list_elements` nằm trong ngưỡng spike: ≤ 1.0 s.

  Ghi output, đã lọc dữ liệu cá nhân, vào report của task. Nếu Pixel đổi chữ hiển thị theo ngôn ngữ máy, dùng chữ đúng của máy.
- [ ] **Step 4: Kiểm tra cuối:** `git diff --quiet main -- <đường dẫn iOS>` exit 0; `Cargo.lock` chỉ thêm `ictl-android`; lệnh grep email trên fixtures rỗng.
- [ ] **Step 5: Commit** `feat(android): AndroidSurface runs the shared loops on a device`.
