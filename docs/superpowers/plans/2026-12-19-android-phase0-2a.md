# Android support — Giai đoạn 0 (spike), 1 (hợp đồng chung), 2a (tầng quyết định) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Đo và quyết định đường điều khiển Android (spike), rồi chuẩn bị nền chung để daemon Android cắm vào mà không làm iPhone hồi quy: kiểu `Platform`, lease dùng chung với id không phải UDID, registry tách theo nền tảng, và tầng quyết định hành vi tách khỏi daemon iOS.

**Architecture:** Hướng C+ của spec. Phần A là các script spike, viết bằng Python thuần (thư viện chuẩn), chạy trên Pixel 5, một máy Samsung và emulator. Phần B thêm `Platform` và crate `ictl-runtime`, chứa lease. Phần C tạo crate `ictl-behavior`, chứa các hàm thuần lấy ra từ `ictl-daemon/src/tools/`. iOS chuyển sang gọi các hàm này mà không đổi hành vi hay chữ trả về.

**Tech Stack:** Rust (workspace hiện có, khóa phiên bản theo D9), Python 3 (thư viện chuẩn, cho spike), adb (platform-tools hệ thống), `appium-uiautomator2-server` (APK release chính thức).

**Spec:** `docs/superpowers/specs/2026-12-19-android-support-design.md`

**Thứ tự và điểm dừng:**
- Phần A chạy trước. Kết thúc bằng báo cáo; **người dùng duyệt** rồi mới chạy B và C (spec mục 8).
- B và C không phụ thuộc kết quả spike, nên plan viết sẵn ở đây.
- Plan cho giai đoạn 2b–4 (`ictl-android`, daemon Android, OEM profile, máy thật) viết **sau** khi duyệt spike, vì UiAutomator2 hay agent tự viết sẽ đổi toàn bộ phần đó.

**Lệch so với spec (cố ý, theo YAGNI; spec sẽ được cập nhật khi đóng giai đoạn 2b):**
- `Link::Tcp` bị bỏ: adb qua TCP hiển thị là `Link::Wifi`, cùng nghĩa với người dùng và agent. `Link::Emulator` chuyển sang giai đoạn 2b, khi `ictl-android` thật sự tạo ra nó. Thêm sớm sẽ buộc mọi `match` của iOS (`devices.rs`, `claim.rs`, `supervise/wda.rs`, `ictl-device`) phải có nhánh chết.
- `Profile` của `ictl-ui` chuyển sang giai đoạn 2b: chưa có fixture Android thì nhánh `Android` không có gì để test.
- `ictl-runtime` ở bản này chỉ có lease. Phần định dạng của `notify` tách ra khi daemon Android cần (giai đoạn 3).

**Branch (theo CLAUDE.md của người dùng):**
- Phần A: `feat/android-spike`
- Phần B: `feat/android-platform-contract`
- Phần C: `refactor/ictl-behavior`

Mỗi phần tách từ `main`, hoặc từ branch phần trước nếu nó chưa merge.

## Global Constraints

- Rust ≥ 1.89 (CI dùng 1.99.1). Mọi dependency mới khai báo trong `[workspace.dependencies]` với phiên bản cố định `=x.y.z` (D9). Crate mới dùng `version.workspace = true` và các trường workspace như `crates/ictl-types/Cargo.toml`.
- Crate mới phải thêm vào `members` trong `Cargo.toml`, vào `[workspace.dependencies]` (`ictl-xxx = { path = "crates/ictl-xxx" }`), và vào vòng `cargo fmt` ở `.github/workflows/ci.yml:66`.
- Chuỗi hiển thị cho người dùng hoặc agent viết song ngữ bằng `ictl_l10n::tr!` / `trf!` (D12). Chuỗi đã có được di chuyển **nguyên văn**, không sửa chữ.
- Không đổi tên tool, tham số hay chữ trả về của MCP (D10).
- Lệnh bắt buộc trước mỗi commit Rust: `cargo fmt -p <crate> -- --check`, `cargo clippy --workspace --all-targets --all-features --locked -- -D warnings`, `cargo test --workspace --all-features --locked`.
- Trước khi merge phần B và phần C, chạy đủ **Required tests** trong `CONTRIBUTING.md` trên iPhone thật:
  - `tests/device/run.py`
  - `tests/device/scenarios.py`
  - `tests/device/compare.py`, so `main` với branch; không bước nào bị đánh dấu SLOWER.
- Commit bằng git identity của người dùng. Không thêm `Co-Authored-By` hay bất kỳ dòng ghi AI nào. Message theo dạng `type(scope): mô tả` như lịch sử repo.
- Script spike chỉ dùng thư viện chuẩn của Python. Không cài gì lên host ngoài `adb`.
- Android hỗ trợ: 11 (API 30) trở lên.

## Review Focus

1. **Nâng cấp trên máy đã có instance iOS.** File `instances/<tên>.env` cũ không có `ICTL_PLATFORM` phải đọc ra `Platform::Ios`. Ghi lại thì phải ra đúng từng byte như cũ. → test ở Task B3.
2. **Đường dẫn lease của UDID iOS không được đổi.** Nếu đổi, daemon bản cũ và bản mới khóa hai file khác nhau, và hai process cùng điều khiển một iPhone trong lúc nâng cấp. → test ở Task B2.
3. **Hai AVD có tên chỉ khác hoa/thường hoặc dấu câu** (`Pixel_7` và `pixel-7`) phải ra hai file lock khác nhau. → test ở Task B2.
4. **Instance iOS mặc định khi chỉ có instance Android có tên:** phải không bị giới hạn. Khi có instance iOS có tên: vẫn bị giới hạn. Khi registry không đọc được: vẫn bị giới hạn, giữ hành vi hiện tại. → test ở Task B4.
5. **Chữ trả về của wait, settle và alert sau khi chuyển crate phải giống từng ký tự.** Agent và regression case dựa vào chúng. → test so chuỗi tiếng Anh chính xác ở Task C1 và C2.

---

## Phần A — Spike (giai đoạn 0, code bỏ đi sau khi xong)

Mọi file của phần này nằm trong `tests/android-spike/`, và có `README.md` ghi rõ "spike, bỏ đi; không phải test chính thức". Spike không viết unit test. Mỗi bước kiểm tra bằng output của lệnh.

Thiết bị: Pixel 5, một máy Samsung của team (ưu tiên One UI 6 trở lên), emulator API 34 và emulator API 30 (Google APIs, x86_64 hoặc arm64 theo host).

### Task A1: adb helper và nhận diện thiết bị

**Files:**
- Create: `tests/android-spike/README.md`
- Create: `tests/android-spike/adb.py`
- Create: `tests/android-spike/identity.py`

**Interfaces:**
- Produces:
  - `adb.py`: `run(serial: str | None, *args: str, timeout: float = 30) -> str` (gọi `adb [-s serial] args…`, lỗi thì raise), `devices() -> list[dict]` (đọc `adb devices -l`, gồm `serial`, `state`, `transport_id`, `model`), `getprop(serial: str, key: str) -> str`.
  - `identity.py` in ra JSON, mỗi thiết bị một dòng: `{"serial","state","ro.serialno","ro.product.manufacturer","ro.product.model","ro.build.version.release","ro.build.version.sdk","ro.build.version.oneui","avd_name","is_emulator"}`.

- [ ] **Step 1: Viết `adb.py` và `identity.py`.** Lấy `avd_name` bằng `adb -s <serial> emu avd name` (lấy dòng đầu), chỉ khi serial bắt đầu bằng `emulator-`.
- [ ] **Step 2: Chạy trên từng loại thiết bị.** Lệnh `python3 tests/android-spike/identity.py`:
  - Pixel 5 qua USB, rồi qua Wi-Fi (`adb tcpip 5555` + `adb connect <ip>:5555`, và thử cả wireless debugging pairing).
  - Samsung, tương tự.
  - Hai emulator chạy cùng lúc.

  Kỳ vọng: cùng một máy thật có cùng `ro.serialno` qua mọi serial. Mỗi emulator có `avd_name` khác nhau.
- [ ] **Step 3: Thử emulator đổi cổng.** Tắt emulator A, bật emulator B trước rồi mới bật A. Chạy lại `identity.py`. Kỳ vọng: serial `emulator-55xx` đổi chỗ cho nhau, còn `avd_name` vẫn đi theo đúng AVD. Ghi kết quả vào `tests/android-spike/out/identity.txt`.
- [ ] **Step 4: Commit.**
```bash
git add tests/android-spike/README.md tests/android-spike/adb.py tests/android-spike/identity.py
git commit -m "test(android-spike): adb helpers and device identity probe"
```
(`out/` thêm vào `.gitignore` của thư mục spike. Kết quả chép vào báo cáo ở Task A6.)

### Task A2: Bootstrap UiAutomator2 server

**Files:**
- Create: `tests/android-spike/agent.py`

**Interfaces:**
- Consumes: `adb.run`, `adb.devices` (Task A1).
- Produces:
  - `fetch(version: str, dest: Path) -> tuple[Path, Path]`: tải hai APK của release `appium-uiautomator2-server` (server và `…-androidTest.apk`), in SHA-256 của từng file.
  - `install(serial, server_apk, test_apk) -> None`: `adb install -r -g` cả hai.
  - `start(serial, host_port: int) -> subprocess.Popen`: `adb -s serial shell am instrument -w -e disableAnalytics true io.appium.uiautomator2.server.test/androidx.test.runner.AndroidJUnitRunner` chạy nền, cộng `adb -s serial forward tcp:<host_port> tcp:6790`.
  - Class `U2(base_url)` với các method: `status()`, `new_session()`, `settings(**kv)`, `source() -> str`, `screenshot() -> bytes` (PNG), `tap(x, y)` (W3C actions), `swipe(x1, y1, x2, y2, ms)`.

- [ ] **Step 1: Viết `agent.py`.** Phiên bản lấy theo **release mới nhất** của `appium/appium-uiautomator2-server` tại ngày chạy spike. Ghi tag và SHA-256 vào đầu file và vào báo cáo.
- [ ] **Step 2: Chạy `python3 tests/android-spike/agent.py --serial <s> --port 8200` trên mỗi thiết bị.** Kỳ vọng: `GET /status` trả `ready` trong ≤ 15 s, `new_session()` trả session id, `source()` trả XML có `<hierarchy`. Endpoint nào trả 404 thì đối chiếu source của server và sửa script. Ghi lại endpoint đúng vào báo cáo, vì phần 2b sẽ dùng.
- [ ] **Step 3: Trên Samsung, chạy lại khi Auto Blocker đang bật.** Ghi thông báo lỗi chính xác của `adb install` và `am instrument`. Đó sẽ là dữ liệu cho `doctor`.
- [ ] **Step 4: Commit.**
```bash
git add tests/android-spike/agent.py
git commit -m "test(android-spike): bootstrap UiAutomator2 server over adb"
```

### Task A3: Đo độ trễ, agent so với shell

**Files:**
- Create: `tests/android-spike/bench.py`

**Interfaces:**
- Consumes: `adb.*` (Task A1), `agent.U2` (Task A2).
- Produces: file `out/bench-<serial>.json`, mỗi chỉ số `{name: {median_s, p90_s, n}}`, với `n = 20`.

Các chỉ số, đo trên Settings → màn hình chính của Settings:

| name | Cách đo |
|---|---|
| `agent.tap_then_elements` | `tap` lên một ô vô hại (ví dụ tiêu đề), rồi đọc `source()` liên tục tới khi hai lần liên tiếp giống nhau. Bỏ thuộc tính `bounds` của các node đang di chuyển ±3 dp: dùng cùng ý tưởng `STILL_TOLERANCE = 3`, so sánh trên danh sách (text, class, bounds làm tròn). |
| `agent.screenshot` | `screenshot()` |
| `agent.list_elements` | `source()` |
| `shell.screenshot` | `adb exec-out screencap -p` |
| `shell.list_elements` | `adb exec-out uiautomator dump /dev/tty` |
| `shell.tap` | `adb shell input tap x y` |

Các bước:

- [ ] **Step 1: Viết `bench.py`.** Trước khi đo, gọi `settings(waitForIdleTimeout=0, waitForSelectorTimeout=0)`.
- [ ] **Step 2: Chạy trên emulator API 34, Pixel 5 và Samsung.** Lệnh `python3 tests/android-spike/bench.py --serial <s>`. Kỳ vọng: in bảng median/p90 và ghi file JSON.
- [ ] **Step 3: Đối chiếu với ngưỡng của spec mục 8.**
  - `tap` + `then=elements` ≤ 1.5 s trên emulator, ≤ 2.0 s trên máy thật.
  - `screenshot` ≤ 0.8 s.
  - `list_elements` ≤ 1.0 s.

  Ghi PASS/FAIL từng chỉ số.
- [ ] **Step 4: Commit.**
```bash
git add tests/android-spike/bench.py
git commit -m "test(android-spike): latency bench for agent and shell paths"
```

### Task A4: Đọc cây UI trên màn hình có animation liên tục

**Files:**
- Create: `tests/android-spike/animated.html`: trang có một spinner CSS `animation: spin 1s linear infinite`, một nút "Target", và một `<video autoplay loop muted>` hoặc canvas vẽ liên tục.
- Create: `tests/android-spike/animated.py`

**Interfaces:**
- Consumes: `adb.*`, `agent.U2`.

- [ ] **Step 1: Viết `animated.py`.**
  - Phục vụ `animated.html` bằng `http.server` trên host.
  - `adb reverse tcp:8765 tcp:8765`.
  - Mở trang bằng `am start -a android.intent.action.VIEW -d http://127.0.0.1:8765/animated.html`.
  - Rồi thử ba cách, mỗi cách 10 lần:
    - (a) `uiautomator dump`
    - (b) `source()` với `waitForIdleTimeout=0`
    - (c) `source()` với cấu hình mặc định
- [ ] **Step 2: Chạy trên emulator API 34 và Pixel 5.** Kỳ vọng ghi được: số lần thành công / lỗi, thông báo lỗi (ví dụ "could not get idle state"), thời gian, và nút "Target" có trong cây hay không.
- [ ] **Step 3: Quyết định theo spec.** Ngưỡng **bắt buộc** là (b) đọc được cây có "Target" ở 10/10 lần.
- [ ] **Step 4: Commit.**
```bash
git add tests/android-spike/animated.html tests/android-spike/animated.py
git commit -m "test(android-spike): tree reads on a continuously animated screen"
```

### Task A5: Handoff USB → Wi-Fi, rút cáp, để không 60 phút

**Files:**
- Create: `tests/android-spike/handoff.py` (tương tác: in hướng dẫn "rút cáp bây giờ", chờ Enter)
- Create: `tests/android-spike/idle.py`

**Interfaces:**
- Consumes: `adb.*`, `agent.*`.

- [ ] **Step 1: Viết `handoff.py`.**
  - Khởi động agent qua USB, rồi `adb tcpip 5555` và `adb connect`. Forward tới cổng 6790 **qua serial Wi-Fi** sang host port thứ hai.
  - Mở luồng đọc `GET /status` mỗi 200 ms qua Wi-Fi.
  - Yêu cầu người chạy rút USB.
  - Ghi lại các thông tin sau:
    - tiến trình `am instrument` (qua USB) có thoát không
    - `/status` qua Wi-Fi có còn trả lời không, và gián đoạn bao lâu
    - nếu agent chết thì khởi động lại qua Wi-Fi mất bao lâu
  - Gửi một `tap` **trong lúc** rút cáp, và kiểm tra nó được thực hiện **đúng 1 lần**. Kiểm tra bằng một trang đếm số lần chạm: dùng lại `animated.html`, thêm bộ đếm click.
- [ ] **Step 2: Chạy trên Pixel 5 và Samsung,** mỗi máy 3 lần. Kỳ vọng theo ngưỡng **bắt buộc** của spec: agent sống, hoặc tự khởi động lại trong ≤ 10 s, và không có lần chạm nào bị lặp.
- [ ] **Step 3: Viết `idle.py`.** Khởi động agent, tắt màn hình bằng `input keyevent 26`, rồi chờ 60 phút; mỗi 5 phút gọi `GET /status` (không đánh thức màn hình). Ghi lại lúc agent chết, nếu có.
- [ ] **Step 4: Chạy `idle.py` trên Pixel 5 và Samsung.** Với Samsung, chạy một lần trước và một lần sau khi đưa agent vào "Never sleeping apps". Kỳ vọng: còn sống sau 60 phút, hoặc tự khởi động lại được ở thao tác tiếp theo.
- [ ] **Step 5: Commit.**
```bash
git add tests/android-spike/handoff.py tests/android-spike/idle.py
git commit -m "test(android-spike): USB to Wi-Fi handoff and idle survival"
```

### Task A6: Báo cáo spike và quyết định

**Files:**
- Create: `docs/dev/android-spike-report.md`

- [ ] **Step 1: Viết báo cáo.** Gồm các phần:
  - thiết bị và phiên bản
  - tag và SHA-256 của APK
  - bảng ngưỡng của spec mục 8, PASS/FAIL theo từng thiết bị
  - endpoint UiAutomator2 đã kiểm chứng
  - hành vi nhận diện thiết bị
  - lỗi Samsung Auto Blocker và Sleeping apps, nguyên văn
  - **quyết định**: giữ UiAutomator2 hay tự viết agent, theo quy tắc ở spec mục 8
  - những gì phần 2b cần biết
- [ ] **Step 2: Commit, rồi dừng.**
```bash
git add docs/dev/android-spike-report.md
git commit -m "docs(dev): Android spike report and agent decision"
```
**Dừng lại.** Gửi báo cáo cho người dùng duyệt. Phần B và C chỉ bắt đầu khi người dùng đồng ý (spec mục 8).

---

## Phần B — Hợp đồng chung (giai đoạn 1)

### Task B1: `Platform` trong `ictl-types`

**Files:**
- Modify: `crates/ictl-types/src/lib.rs` (sau `Link`, quanh dòng 28; `DeviceInfo` quanh dòng 44)
- Test: trong cùng file, `#[cfg(test)] mod tests` (thêm nếu chưa có)

**Interfaces:**
- Produces:
  - `pub enum Platform { #[default] Ios, Android }`, với derive `Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize`, và `#[serde(rename_all = "lowercase")]`.
  - `impl Platform { pub fn parse(s: &str) -> Option<Self>; pub fn as_str(self) -> &'static str }`. `parse` không phân biệt hoa/thường, chấp nhận `"ios"` và `"android"`, và `""` → `Some(Ios)`.
  - `DeviceInfo` thêm `pub platform: Platform`. Struct đã có `#[serde(default)]` ở mức struct, nên JSON cũ thiếu trường này đọc ra `Ios`.

- [ ] **Step 1: Viết test.**
```rust
#[test]
fn platform_parses_and_defaults_to_ios() {
    assert_eq!(Platform::parse("android"), Some(Platform::Android));
    assert_eq!(Platform::parse("IOS"), Some(Platform::Ios));
    assert_eq!(Platform::parse(""), Some(Platform::Ios));
    assert_eq!(Platform::parse("tizen"), None);
    assert_eq!(Platform::Android.as_str(), "android");
}

#[test]
fn device_info_without_platform_reads_as_ios() {
    let i: DeviceInfo = serde_json::from_str(r#"{"udid":"x","name":"n","product_type":"iPhone15,2","product_version":"27.1"}"#).unwrap();
    assert_eq!(i.platform, Platform::Ios);
    let back = serde_json::to_value(&i).unwrap();
    assert_eq!(back["platform"], "ios");
}
```
- [ ] **Step 2: Chạy và xác nhận test fail.** `cargo test -p ictl-types platform` → FAIL (`Platform` chưa có).
- [ ] **Step 3: Thêm `Platform` và trường `DeviceInfo::platform`.** Sửa mọi chỗ dựng `DeviceInfo { … }` bằng literal mà thiếu `..Default::default()`: `cargo build --workspace --all-targets` sẽ chỉ ra.
- [ ] **Step 4: Chạy lại.** `cargo test --workspace --all-features --locked` → PASS.
- [ ] **Step 5: Commit.**
```bash
git add crates/ictl-types/src/lib.rs $(git diff --name-only)
git commit -m "feat(types): Platform and DeviceInfo.platform (defaults to iOS)"
```

### Task B2: Crate `ictl-runtime` chứa lease, và tên file lock cho id không phải UDID

**Files:**
- Create: `crates/ictl-runtime/Cargo.toml` (deps: `ictl-types`, `ictl-fs`, `serde`, `serde_json`, cùng các dep mà `lease.rs` đang dùng; dev-deps giữ như hiện tại)
- Create: `crates/ictl-runtime/src/lib.rs` (`pub mod lease;`)
- Move: `crates/ictl-daemon/src/lease.rs` → `crates/ictl-runtime/src/lease.rs` (dùng `git mv`, kèm tests trong file)
- Modify: `crates/ictl-daemon/src/lib.rs`: thay `mod lease;` bằng `pub(crate) use ictl_runtime::lease;`. Mọi chỗ gọi `crate::lease::…` giữ nguyên.
- Modify: `crates/ictl-daemon/Cargo.toml`, `Cargo.toml` (members, workspace.dependencies), `.github/workflows/ci.yml:66` (thêm `ictl-runtime` vào vòng fmt)

**Interfaces:**
- Produces: trong `ictl_runtime::lease`, các API public đang có của `lease.rs` giữ nguyên (`Holder`, `Lease`, `Hold`, `Claim`, `try_claim`…). Thêm:
  - `pub fn lock_file_name(id: &str) -> io::Result<String>`
  - `fn path(dir, id)` gọi `lock_file_name`.
  - `Holder::with_device` đổi kiểu tham số thành `Option<&ictl_types::DeviceInfo>`. Đây là cùng một kiểu, vì `ictl_device::DeviceInfo` là re-export.

Quy tắc của `lock_file_name`:
- `id` thỏa `valid_udid`, tức chỉ gồm chữ, số, gạch ngang, dài 1–64: **giữ nguyên hành vi cũ**, trả `"<ID viết hoa>.lock"`.
- Ngược lại, `id` không rỗng và dài ≤ 256: trả `"X-<slug>-<hash>.lock"`, trong đó:
  - `slug` = `id`, mỗi ký tự không phải ASCII alphanumeric thay bằng `-`, cắt còn 40 ký tự, giữ hoa/thường;
  - `hash` = FNV-1a 64-bit của byte `id` gốc, 16 chữ số hex thường.
- `id` rỗng hoặc dài hơn 256: `Err(InvalidInput)`.

- [ ] **Step 1: Viết test trong `crates/ictl-runtime/src/lease.rs`.**
```rust
#[test]
fn lock_file_name_keeps_usbmuxd_udids_unchanged() {
    assert_eq!(lock_file_name("00008110-001a2b3c4d5e801e").unwrap(), "00008110-001A2B3C4D5E801E.lock");
}

#[test]
fn lock_file_name_encodes_android_ids_without_collisions() {
    let a = lock_file_name("emulator:Pixel_7_API_34").unwrap();
    let b = lock_file_name("emulator:pixel-7-api-34").unwrap();
    assert!(a.starts_with("X-emulator-Pixel-7-API-34-") && a.ends_with(".lock"), "{a}");
    assert_ne!(a, b);
    assert_eq!(a, lock_file_name("emulator:Pixel_7_API_34").unwrap(), "stable");
    assert!(lock_file_name("").is_err());
    assert!(lock_file_name(&"x:".repeat(200)).is_err());
}

#[test]
fn an_android_id_can_be_claimed_and_is_exclusive() {
    let dir = tempfile::tempdir().unwrap(); // hoặc helper thư mục tạm mà tests hiện có trong file đang dùng
    let id = "emulator:Pixel_7_API_34";
    let first = try_claim(dir.path(), id, Holder::instance("a")).unwrap();
    assert!(matches!(first, Claim::Got(_)));
    assert!(matches!(try_claim(dir.path(), id, Holder::instance("b")).unwrap(), Claim::Held(_)));
}
```
(Tham số của `try_claim` lấy đúng theo signature hiện có trong file.)
- [ ] **Step 2: Chạy và xác nhận test fail.** `cargo test -p ictl-runtime lock_file_name` → FAIL.
- [ ] **Step 3: Tạo crate, `git mv` file, và implement `lock_file_name`.** Viết FNV-1a ngay trong file (offset basis `0xcbf29ce484222325`, prime `0x100000001b3`), không thêm dependency. Sửa doc comment đầu module: "UDID" → "device id (UDID, hoặc id Android theo spec mục 5.3)".
- [ ] **Step 4: Chạy lại.**
  - `cargo test --workspace --all-features --locked` → PASS, gồm cả test cũ của lease.
  - `cargo clippy --workspace --all-targets --all-features --locked -- -D warnings` → không có cảnh báo.
- [ ] **Step 5: Commit.**
```bash
git add -A crates/ictl-runtime crates/ictl-daemon Cargo.toml Cargo.lock .github/workflows/ci.yml
git commit -m "refactor(runtime): move device leases to ictl-runtime and allow Android device ids"
```

### Task B3: `ICTL_PLATFORM` trong registry instance

**Files:**
- Modify: `crates/ictl-protocol/src/env.rs` (thêm hằng; thêm `var(PLATFORM, …)` vào bảng biến quanh dòng 120–140, cùng `Kind` với các khóa managed đang có)
- Modify: `crates/ictl-protocol/src/instance.rs`:
  - `MANAGED` (dòng 33)
  - `Managed` (khoảng dòng 169)
  - `Pending` (khoảng dòng 188)
  - `Scan` (khoảng dòng 199)
  - `parse_registered`, `render`
- Test: `crates/ictl-protocol/src/tests.rs`, hoặc module test của `instance.rs` nếu đã có

**Interfaces:**
- Consumes: `ictl_types::Platform` (Task B1).
- Produces:
  - `pub const PLATFORM: &str = "ICTL_PLATFORM";` trong `env`.
  - `MANAGED: [&str; 6]`, có thêm `env::PLATFORM`.
  - `Managed { …, pub platform: Platform }`: thiếu khóa thì là `Ios`; giá trị lạ thì `InvalidData` với chữ `"{name}.env: unknown ICTL_PLATFORM {v}"`.
  - `Pending { …, #[serde(default)] pub platform: Platform }`.
  - `Scan::any_for(&self, platform: Platform) -> bool`: có instance có tên (đã đăng ký hoặc đang đặt chỗ) **cùng nền tảng**.
  - `render` chỉ ghi dòng `ICTL_PLATFORM=android` khi là Android, ghi ngay sau `IPHONE_UDID`. Với iOS thì không ghi gì, để file cũ giữ nguyên từng byte.

- [ ] **Step 1: Viết test.**
```rust
#[test]
fn an_env_file_without_platform_is_ios_and_renders_unchanged() {
    let old = render(&sample_registered("pixel", Platform::Ios)).unwrap(); // sample_registered: helper test mới, dựng Registered đủ khóa
    let r = parse_registered("pixel", &old).unwrap();
    assert_eq!(r.managed.platform, Platform::Ios);
    assert!(!old.contains("ICTL_PLATFORM"));
    assert_eq!(render(&r).unwrap(), old);
}

#[test]
fn an_android_instance_round_trips() {
    let text = render(&sample_registered("pixel", Platform::Android)).unwrap();
    assert!(text.contains("\nICTL_PLATFORM=android\n"));
    assert_eq!(parse_registered("pixel", &text).unwrap().managed.platform, Platform::Android);
}

#[test]
fn an_unknown_platform_is_refused() {
    let text = render(&sample_registered("pixel", Platform::Ios)).unwrap().replace("IPHONE_UDID=", "ICTL_PLATFORM=tizen\nIPHONE_UDID=");
    assert!(parse_registered("pixel", &text).is_err());
}

#[test]
fn any_for_counts_only_the_same_platform() {
    let scan = Scan { registered: vec![sample_registered("pixel", Platform::Android)], pending: vec![] };
    assert!(scan.any());
    assert!(scan.any_for(Platform::Android));
    assert!(!scan.any_for(Platform::Ios));
}
```
- [ ] **Step 2: Chạy và xác nhận test fail.** `cargo test -p ictl-protocol platform` → FAIL.
- [ ] **Step 3: Implement theo phần Interfaces.** Sửa mọi chỗ dựng `Managed { … }` / `Pending { … }` (trong `apps/iphone-control/src/instance_cmd.rs` và các test) để thêm `platform: Platform::Ios`. Phần thêm cờ `--platform` cho lệnh `instance add` **không** nằm trong task này; nó thuộc giai đoạn 3.
- [ ] **Step 4: Chạy lại.** `cargo test --workspace --all-features --locked` → PASS.
- [ ] **Step 5: Commit.**
```bash
git add crates/ictl-protocol apps/iphone-control
git commit -m "feat(protocol): ICTL_PLATFORM in instance registry, iOS when absent"
```

### Task B4: Daemon đọc nền tảng, lọc restricted mode, từ chối chạy Android

**Files:**
- Modify: `crates/ictl-daemon/src/config.rs`: `Config` (khoảng dòng 24), `from_env` (khoảng dòng 216–280)
- Modify: `crates/ictl-daemon/src/claim.rs:263-269` (`restricted_scan`)
- Modify: `crates/ictl-daemon/src/lib.rs`, hoặc điểm khởi động daemon được gọi từ `apps/iphone-control/src/main.rs:529` (`Command::Daemon`)
- Test: `crates/ictl-daemon/src/core/tests.rs` (theo pattern test claim/registry hiện có), cộng test trong `config.rs`

**Interfaces:**
- Consumes: `Platform` (Task B1), `env::PLATFORM` và `Scan::any_for` (Task B3).
- Produces:
  - `Config { …, pub platform: Platform }`. Đọc từ `ICTL_PLATFORM` qua `Platform::parse`. Giá trị lạ thì từ chối khởi động.
  - `restricted_scan` dùng `s.any_for(self.cfg.platform)` thay cho `s.any()`. Registry không đọc được (`Err`) thì **vẫn** restricted, như hiện nay.
  - Khởi động daemon với `platform == Android` thì trả lỗi và thoát mã khác 0, với chữ:
    `tr!("这个版本还不能控制 Android 设备（ICTL_PLATFORM=android）", "This version cannot control Android devices yet (ICTL_PLATFORM=android)")`

    Thông báo này là tạm thời: giai đoạn 3 thay bằng việc chạy `ictl_android_daemon`.

- [ ] **Step 1: Viết test.**
```rust
#[test]
fn default_instance_is_unrestricted_when_only_android_instances_exist() { /* registry tạm có pixel.env với ICTL_PLATFORM=android → !daemon.restricted() */ }
#[test]
fn default_instance_stays_restricted_with_an_ios_named_instance() { /* ipad.env, không có ICTL_PLATFORM → daemon.restricted() */ }
#[test]
fn default_instance_stays_restricted_when_the_registry_cannot_be_read() { /* giữ hành vi hiện có: registry không đọc được → restricted */ }
#[test]
fn an_unknown_platform_stops_the_daemon_from_starting() { /* ICTL_PLATFORM=tizen → lỗi cấu hình */ }
```
Dựng `Daemon` và registry tạm bằng đúng helper mà các test restricted mode hiện có trong `core/tests.rs` đang dùng. Tìm bằng `grep -n restricted crates/ictl-daemon/src/core/tests.rs`.
- [ ] **Step 2: Chạy và xác nhận test fail.** `cargo test -p ictl-daemon restricted` → các test mới FAIL.
- [ ] **Step 3: Implement theo phần Interfaces.**
- [ ] **Step 4: Chạy lại.**
  - `cargo test --workspace --all-features --locked` → PASS.
  - `ICTL_PLATFORM=android target/debug/iphone-control daemon` → in đúng câu tiếng Anh ở trên (khi `LANG=en`), và thoát với mã khác 0.
- [ ] **Step 5: Chạy Required tests trên iPhone.** `run.py`, `scenarios.py`, rồi `compare.py` so `main` với branch, theo `CONTRIBUTING.md`. Kỳ vọng: tất cả PASS, không bước nào SLOWER.
- [ ] **Step 6: Commit.**
```bash
git add crates/ictl-daemon apps/iphone-control
git commit -m "feat(daemon): per-platform restricted mode; refuse ICTL_PLATFORM=android for now"
```

---

## Phần C — Tầng quyết định `ictl-behavior` (giai đoạn 2a)

Nguyên tắc chung cho mọi task của phần C:
- Đây là **di chuyển**, không viết lại. Thân hàm, hằng số, chuỗi `tr!` và test đi kèm được chuyển nguyên văn bằng cắt/dán.
- Trong `ictl-behavior`, hàm nào trước đây trả `crate::error::Error` nay trả `String`. Daemon bọc lại bằng `.into()` (`Error: From<String>` đã có sẵn, vì `wait_timeout` đang dùng `.into()`).
- Visibility đổi từ `pub(super)` / `pub(in crate::tools)` thành `pub`.
- Daemon xóa bản cũ, `use ictl_behavior::…` thay vào. Không để lại hai bản.

### Task C1: Tạo crate, chuyển selector và settle

**Files:**
- Create: `crates/ictl-behavior/Cargo.toml` (deps: `ictl-ui`, `ictl-imaging`, `ictl-protocol`, `ictl-l10n`, `serde_json`, `tokio` với feature `time`, đều lấy từ workspace)
- Create: `crates/ictl-behavior/src/lib.rs`: module doc nêu quy tắc chống lệch của spec mục 5.2, cộng `pub mod selector; pub mod settle;`
- Create: `crates/ictl-behavior/src/selector.rs`: chuyển `ui_selector`, `describe_selector` từ `crates/ictl-daemon/src/tools/mod.rs:66-104`
- Create: `crates/ictl-behavior/src/settle.rs`: chuyển từ các file sau:
  - `tools/mod.rs`: `STILL_TOLERANCE`, `VISUAL_SETTLE_BELOW`, `VISUAL_STILL`, `LOCAL_MOTION`
  - `tools/observe.rs:675-800`: `Seen`, `SEEN_FRESH`, `Change`, `compare`, `change_text`, `Repeats`, `repeat_text`
  - `tools/feed_settle.rs:27-110`: `FEED_STILL_WINDOW`, `TRACKER_SAMPLE_STEP`, `Verdict`, `FeedTracker`, cộng các test thuần `tracker_*`
  - Test `screen_change_is_judged_by_tree_then_picture` và `the_same_action_leaving_the_screen_unchanged_is_counted` từ `tools/mod.rs`
- Modify: `crates/ictl-daemon/src/tools/{mod.rs,observe.rs,feed_settle.rs}` (xóa bản cũ, thêm `use ictl_behavior::{selector::*, settle::*}`), `crates/ictl-daemon/Cargo.toml`, `Cargo.toml`, `.github/workflows/ci.yml:66`

**Interfaces:**
- Produces (đều `pub`, signature giữ nguyên như bản cũ):
  - `ui_selector(text, &ElementSelector) -> Selector`
  - `describe_selector(text, &ElementSelector) -> String`
  - `Seen { pub tree, pub thumb }`, với `saw_tree`, `saw_thumb`, `take_fresh`
  - `Change`, `compare(&Seen, Option<&Tree>, Option<&[u8]>) -> Change`, `change_text(Change) -> String`
  - `Repeats::{start(&mut, &Request), settled(&mut, Change) -> u32}`, `repeat_text(u32) -> String`
  - `FeedTracker::{new(Duration), reset, push(Instant, &[u8]) -> Verdict}`, `Verdict`
  - các hằng số kể trên

- [ ] **Step 1: Thêm test khóa chữ** vào `settle.rs` trước khi di chuyển (Review Focus 5), chạy với `ictl_l10n` ở tiếng Anh theo cách mà các test hiện có làm:
```rust
#[test]
fn change_text_is_unchanged() {
    assert_eq!(change_text(Change::Changed), "; the screen changed since before the action");
    assert_eq!(change_text(Change::Unknown), "");
    assert!(repeat_text(1).is_empty());
    assert!(repeat_text(3).starts_with("; this exact action has now left the screen unchanged 3 times in a row"));
}
```
- [ ] **Step 2: Tạo crate và chuyển code cùng test.** Trong daemon, sửa đường dẫn `use` cho tới khi build được.
- [ ] **Step 3: Chạy test.**
  - `cargo test -p ictl-behavior` → PASS, gồm test đã chuyển và test khóa chữ.
  - `cargo test --workspace --all-features --locked` → PASS.
  - `cargo clippy --workspace --all-targets --all-features --locked -- -D warnings` → sạch.
- [ ] **Step 4: Kiểm tra không còn bản thứ hai.** `grep -rn "fn compare\|struct FeedTracker\|fn describe_selector" crates/ictl-daemon/src` → không có kết quả.
- [ ] **Step 5: Commit.**
```bash
git add -A crates/ictl-behavior crates/ictl-daemon Cargo.toml Cargo.lock .github/workflows/ci.yml
git commit -m "refactor(behavior): move selector and settle decisions out of the iOS daemon"
```

### Task C2: Chuyển wait và các ghi chú màn hình

**Files:**
- Create: `crates/ictl-behavior/src/wait.rs`: chuyển từ `tools/observe.rs:425-535` (`wait_interrupted`, `wait_match`, `Waited`, `wait_timeout`, `wait_locked`), cùng `mod wait_tests`
- Create: `crates/ictl-behavior/src/notes.rs`: chuyển từ `tools/observe.rs` các hàm `middle_is_empty`, `no_elements_text`, `element_data`, `alert_msg`, `blocking`, `incomplete_note`, `alert_note`, cùng các test liên quan (ví dụ `incomplete_note_reports_each_native_ax_cutoff_reason`, `no_match_with_filter_names_the_filter`)
- Modify: `crates/ictl-daemon/src/tools/observe.rs`, `tools/mod.rs`, và các chỗ gọi

**Interfaces:**
- Produces:
  - `wait_match(&Tree, Selector, &str, bool, Duration) -> Option<String>`
  - `Waited::{NotAppeared, Present, Unread, Covered}`, `Waited::after(&Tree, Selector, bool) -> Waited`
  - `wait_timeout(&str, bool, Duration, Waited) -> String` (**đổi kiểu trả về**: trước là `Error`, nay là `String`)
  - `wait_interrupted(&str, Duration) -> String`, `wait_locked() -> String` (cũng từ `Error` sang `String`)
  - `middle_is_empty(&Tree, f64) -> bool`, `no_elements_text(&str, usize) -> String`, `element_data(&Element) -> ElementData`, `alert_msg(&str) -> String`, `blocking(&str) -> String`, `incomplete_note(&Tree) -> Option<String>`, `alert_note(&Tree) -> String`

- [ ] **Step 1: Thêm test khóa chữ** vào `wait.rs`:
```rust
#[test]
fn wait_texts_are_unchanged() {
    let t = Duration::from_secs(5);
    assert_eq!(wait_timeout("OK", false, t, Waited::NotAppeared),
        "No element containing \"OK\" appeared within 5 s; take a screenshot to look at the screen");
    assert_eq!(wait_timeout("OK", false, t, Waited::Present),
        "\"OK\" did not disappear within 5.0 s; take a screenshot");
    assert_eq!(wait_locked(),
        "The phone locked while waiting, so disappearance can't be confirmed; wait again once it is unlocked");
}
```
- [ ] **Step 2: Chuyển code cùng test.** Ở daemon, mọi chỗ gọi `wait_timeout(…)`, `wait_interrupted(…)`, `wait_locked()` thêm `.into()` để vẫn ra `Error::Msg` như cũ.
- [ ] **Step 3: Chạy lại.** `cargo test --workspace --all-features --locked` và clippy → PASS.
- [ ] **Step 4: Commit.**
```bash
git add -A crates/ictl-behavior crates/ictl-daemon
git commit -m "refactor(behavior): move wait and screen notes out of the iOS daemon"
```

### Task C3: Chuyển phần quyết định của scroll_collect

**Files:**
- Create: `crates/ictl-behavior/src/scroll.rs`: chuyển từ `crates/ictl-daemon/src/tools/scroll.rs:110-270` (`unchanged_viewport`, `stop_reason`, `visible_page`, `row_y`, `visible_match`, `key`, `new_rows`, `overlap_rows`, `without_still_column`), cùng toàn bộ `mod tests` (dòng 270 trở đi)
- Modify: `crates/ictl-daemon/src/tools/scroll.rs`: chỉ còn `impl Daemon { scroll_collect }`, gọi qua `ictl_behavior::scroll::*`

**Interfaces:**
- Produces: `pub fn unchanged_viewport(&Tree, &Tree) -> bool`, `pub fn stop_reason(bool, bool, bool, bool) -> Option<ScrollStop>`, `pub fn visible_page(&Tree, bool) -> Vec<&Element>`, `pub fn visible_match<'a>(&[&'a Element], &str) -> Option<&'a Element>`, `pub fn new_rows<'a>(&[&Element], &[&'a Element]) -> Vec<&'a Element>`, `pub fn overlap_rows<'a>(…) -> Vec<&'a Element>`. Các helper còn lại để private.

- [ ] **Step 1: Chuyển code cùng test.** Không thêm test mới: bộ test hiện có (`overlap_preserves_…`, `rows_are_matched_…`, `a_covered_row_cannot_stop_the_search`, …) đi theo code và là bằng chứng.
- [ ] **Step 2: Chạy lại.** `cargo test -p ictl-behavior scroll` → PASS, cùng số test như trước khi chuyển. Đếm bằng `cargo test -p ictl-daemon scroll -- --list` trên `main` để so.
- [ ] **Step 3: Chạy workspace.** `cargo test --workspace --all-features --locked` và clippy → PASS.
- [ ] **Step 4: Commit.**
```bash
git add -A crates/ictl-behavior crates/ictl-daemon
git commit -m "refactor(behavior): move scroll-collect decisions out of the iOS daemon"
```

### Task C4: Chuyển phần quyết định của tap theo chữ

**Files:**
- Create: `crates/ictl-behavior/src/target.rs`: chuyển từ `crates/ictl-daemon/src/tools/input/search.rs` các mục `SEARCH_SWIPE_SECONDS`, `TARGET_REST_GAP`, `TARGET_REST_MAX`, `target_place`, `target_at_rest`, `reachable_in`, `reachable`, `reachable_exact`, `search_stroke`, `TargetDrift`, `target_context_drift`, cùng test liên quan (`a_scroll_search_stops_only_on_an_exact_match`, `a_search_scroll_is_a_short_vertical_stroke_in_the_middle` trong `tools/mod.rs`, và test trong `search.rs`)
- Không chuyển: `ref_of` và các phần dùng `ictl_ax::node::ElementRef`. Đó là cơ chế `LastRead` riêng của iOS native, sẽ xem lại ở giai đoạn 2b.
- Modify: `crates/ictl-daemon/src/tools/input/search.rs`, `tools/mod.rs`

**Interfaces:**
- Produces:
  - `target_place(&Tree, Selector, usize) -> Option<((i64, i64), (i64, i64))>`
  - `async fn target_at_rest(Tree, (Selector, usize), (Duration, Duration), impl AsyncFnMut() -> Option<Tree>) -> Tree`
  - `reachable(&Tree, Selector, usize) -> bool`, `reachable_exact(&Tree, Selector, usize) -> bool`
  - `search_stroke(f64, f64, bool) -> ((f64, f64), (f64, f64))`
  - `target_context_drift(…) -> Option<TargetDrift>`, signature giữ nguyên

- [ ] **Step 1: Chuyển code cùng test.**
- [ ] **Step 2: Chạy lại.** `cargo test --workspace --all-features --locked` và clippy → PASS.
- [ ] **Step 3: Kiểm tra không còn bản thứ hai.** `grep -rn "fn target_place\|fn reachable_exact\|fn search_stroke" crates/ictl-daemon/src` → không có kết quả.
- [ ] **Step 4: Commit.**
```bash
git add -A crates/ictl-behavior crates/ictl-daemon
git commit -m "refactor(behavior): move tap-by-text target decisions out of the iOS daemon"
```

### Task C5: Ghi quy tắc chống lệch và kiểm tra trên iPhone

**Files:**
- Modify: `CONTRIBUTING.md`: thêm một mục ngắn. Quy tắc hành vi (khi nào màn hình ổn định, chạm vào đâu, chữ của wait, alert, scroll) **chỉ** được sửa trong `crates/ictl-behavior`; `crates/ictl-daemon/src/tools/` chỉ chứa I/O. Trỏ tới spec mục 5.2.
- Modify: `docs/decisions.md`: thêm D29 "C+: daemon Android riêng, `ictl-runtime` và `ictl-behavior` dùng chung (2026-12-19)", theo đúng định dạng các mục D hiện có (bối cảnh, quyết định, lý do, đánh đổi, khi nào xem lại), trỏ tới spec.
- Modify: `docs/architecture.md`: thêm `ictl-runtime` và `ictl-behavior` vào phần liệt kê crate.

- [ ] **Step 1: Viết ba thay đổi doc ở trên.**
- [ ] **Step 2: Chạy Required tests trên iPhone.** `run.py --repeat 5 --json` cho `main` và cho branch, rồi `compare.py main.json branch.json`; cộng `scenarios.py`. Kỳ vọng: exit 0, không bước nào SLOWER, mọi scenario PASS.
- [ ] **Step 3: Chạy kiểm tra offline.** `python3 tests/check_regression_cases.py` → exit 0. Tên test đã chuyển vẫn tồn tại trong `crates/`, nên catalog không gãy.
- [ ] **Step 4: Commit.**
```bash
git add CONTRIBUTING.md docs/decisions.md docs/architecture.md
git commit -m "docs: D29 shared behavior layer for iOS and Android"
```

---

## Sau plan này

Khi phần A đã được duyệt và B, C đã merge, viết plan cho giai đoạn 2b–4. Đầu vào là báo cáo spike. Plan đó sẽ gồm:
- `ictl-android`: adb client, client agent, ánh xạ cây UI, quy đổi dp, profile `Android` của `ictl-ui`, `Link::Emulator`.
- `ictl-android-daemon`, cùng `--platform` cho `instance add` và `setup`.
- `OemProfile`.
- Nút `back`/`recents` trên MCP và hướng dẫn MCP theo nền tảng.
- `doctor` cho Android, cùng job CI emulator.
- Kiểm chứng trên Pixel 5 và Samsung.
