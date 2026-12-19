# Android support — Giai đoạn 0 (spike) và 1 (tầng quyết định, bản copy) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Đo và quyết định đường điều khiển Android (spike), rồi dựng crate `ictl-behavior` chứa bản copy tầng quyết định của iOS, kèm cơ chế nhắc khi bản gốc đổi, mà **không sửa một dòng nào** của code iOS.

**Architecture:** Hướng C+ của spec, bản sửa đổi "không đụng iOS" (spec mục 4, 5.0, 5.2). Phần A là các script spike, viết bằng Python thuần (thư viện chuẩn), chạy trên Pixel 5, một máy Samsung và emulator. Phần B tạo crate `ictl-behavior`: copy các hàm thuần từ `ictl-daemon/src/tools/`, ghi nguồn gốc từng mục vào `ios-sources.json`, và thêm script `tests/check_behavior_sync.py` để nhắc khi bản gốc đổi. `ictl-daemon` không phụ thuộc crate mới và không đổi.

**Tech Stack:** Rust (workspace hiện có, khóa phiên bản theo D9), Python 3 (thư viện chuẩn, cho spike và script đồng bộ), adb (platform-tools hệ thống), `appium-uiautomator2-server` (APK release chính thức).

**Spec:** `docs/superpowers/specs/2026-12-19-android-support-design.md`

**Thứ tự và điểm dừng:**
- Phần A chạy trước. Kết thúc bằng báo cáo; **người dùng duyệt** rồi mới chạy B (spec mục 8).
- B không phụ thuộc kết quả spike, nên plan viết sẵn ở đây.
- Plan cho giai đoạn 2–4 (`ictl-android`, tầng điều phối, daemon Android với lease và registry riêng, `Platform`, MCP theo nền tảng, OEM profile, máy thật) viết **sau** khi duyệt spike, vì UiAutomator2 hay agent tự viết sẽ đổi toàn bộ phần đó.

**Đổi so với bản plan trước** (người dùng chốt "không đụng iOS", 2026-12-19):
- Bỏ phần "hợp đồng chung" cũ (`Platform` trong `DeviceInfo`, crate `ictl-runtime`, `ICTL_PLATFORM` trong registry, lọc restricted mode trong daemon iOS). Android sẽ có lease và registry riêng ở giai đoạn 3, nên những thay đổi đó không còn cần, và chúng đều sửa vào daemon iOS.
- Phần tầng quyết định đổi từ **di chuyển** sang **copy**. Daemon iOS giữ nguyên.

**Branch (theo CLAUDE.md của người dùng):**
- Phần A: `feat/android-spike`
- Phần B: `feat/ictl-behavior`

Mỗi phần tách từ `main`.

## Global Constraints

- **Đường dẫn iOS không đổi** (spec mục 5.0): `crates/ictl-daemon`, `crates/ictl-device`, `crates/ictl-wda`, `crates/ictl-ax`, `crates/ictl-sign`, `crates/ictl-unlock`, `crates/ictl-webinspector`, `crates/ictl-video`. Mỗi task kết thúc bằng `git diff --quiet main -- <các đường dẫn đó>` (exit 0).
- `Cargo.lock` chỉ được **thêm** mục `ictl-behavior`; không mục nào khác đổi phiên bản. `ictl-behavior` chỉ dùng dependency đã có trong workspace.
- Rust ≥ 1.89 (CI dùng 1.99.1). Crate mới dùng `version.workspace = true` và các trường workspace như `crates/ictl-types/Cargo.toml`; thêm vào `members` trong `Cargo.toml`, vào `[workspace.dependencies]` (`ictl-behavior = { path = "crates/ictl-behavior" }`), và vào vòng `cargo fmt` ở `.github/workflows/ci.yml:66`.
- Chuỗi hiển thị cho người dùng hoặc agent viết song ngữ bằng `ictl_l10n::tr!` / `trf!` (D12). Chuỗi copy từ iOS giữ **nguyên văn** cả hai ngôn ngữ.
- Lệnh bắt buộc trước mỗi commit Rust: `cargo fmt -p ictl-behavior -- --check`, `cargo clippy --workspace --all-targets --all-features --locked -- -D warnings`, `cargo test --workspace --all-features --locked`.
- Required tests trên iPhone: phần B không đụng crate dùng chung nào ngoài việc thêm crate mới vào workspace, nên theo spec mục 7 chỉ cần CI. Chạy `tests/device/run.py` **một lần** trên iPhone trước khi merge, làm kiểm tra khói.
- Commit bằng git identity của người dùng. Không thêm `Co-Authored-By` hay bất kỳ dòng ghi AI nào. Message theo dạng `type(scope): mô tả` như lịch sử repo.
- Script spike và script đồng bộ chỉ dùng thư viện chuẩn của Python. Không cài gì lên host ngoài `adb`.
- Android hỗ trợ: 11 (API 30) trở lên.

## Review Focus

1. **Bản copy trả chữ khác bản iOS.** Agent và prompt QA dựa vào chữ của wait, settle, alert, scroll; bản Android phải giống từng ký tự. → test khóa chữ ở Task B2 và B3, viết từ chuỗi đọc trong file gốc iOS.
2. **Sửa một mục không được copy trong cùng file gốc** (ví dụ một hàm khác trong `observe.rs`) không được làm script báo. Nếu báo nhầm thường xuyên, người dùng sẽ bỏ qua cả cảnh báo thật. → test ở Task B1.
3. **Mục gốc bị đổi tên hoặc xóa** phải được báo là `MISSING`, không được im lặng coi như không đổi. → test ở Task B1.
4. **Dấu ngoặc nhọn trong chuỗi** (`"{x}"` trong `trf!`, `'{'`) không được làm script cắt sai thân hàm. → test ở Task B1.
5. **CI checkout nông** (`fetch-depth: 1`): script so bằng hash nên phải chạy được mà không cần lịch sử git. Bước kiểm tra ranh giới iOS thì cần lịch sử, nên phải checkout đủ. → Task B1 (test không dùng git) và B6 (cấu hình job).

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
- [ ] **Step 2: Chạy `python3 tests/android-spike/agent.py --serial <s> --port 8200` trên mỗi thiết bị.** Kỳ vọng: `GET /status` trả `ready` trong ≤ 15 s, `new_session()` trả session id, `source()` trả XML có `<hierarchy`. Endpoint nào trả 404 thì đối chiếu source của server và sửa script. Ghi lại endpoint đúng vào báo cáo, vì giai đoạn 2 sẽ dùng.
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
  - những gì giai đoạn 2 cần biết
- [ ] **Step 2: Commit, rồi dừng.**
```bash
git add docs/dev/android-spike-report.md
git commit -m "docs(dev): Android spike report and agent decision"
```
**Dừng lại.** Gửi báo cáo cho người dùng duyệt. Phần B chỉ bắt đầu khi người dùng đồng ý (spec mục 8).

---


## Phần B — `ictl-behavior`, bản copy tầng quyết định (giai đoạn 1)

Nguyên tắc chung cho mọi task của phần B:
- Đây là **copy**, không di chuyển. File trong `crates/ictl-daemon` không được đổi, kể cả để thêm `pub`.
- Thân hàm, hằng số, chuỗi `tr!`/`trf!` và test đi kèm copy nguyên văn. Chỉ sửa những gì bắt buộc để build được ngoài daemon:
  - Hàm trả `crate::error::Error` trong bản gốc thì bản copy trả `String`, cùng nội dung chữ.
  - `pub(super)` / `pub(in crate::tools)` đổi thành `pub`.
  - Đường dẫn `use` trỏ sang crate tương ứng (`ictl_ui`, `ictl_protocol`, `ictl_imaging`, `ictl_l10n`).
- Mỗi mục copy được ghi vào `crates/ictl-behavior/ios-sources.json` bằng `check_behavior_sync.py --add` (Task B1). Hash là của **bản gốc**, nên các chỉnh sửa bắt buộc ở bản copy không làm script báo.
- Mỗi task kết thúc bằng hai kiểm tra:
  - `python3 tests/check_behavior_sync.py --strict` → exit 0.
  - `git diff --quiet main -- crates/ictl-daemon crates/ictl-device crates/ictl-wda crates/ictl-ax crates/ictl-sign crates/ictl-unlock crates/ictl-webinspector crates/ictl-video` → exit 0.

### Task B1: Crate `ictl-behavior` và script đồng bộ

**Files:**
- Create: `crates/ictl-behavior/Cargo.toml` (deps: `ictl-ui`, `ictl-imaging`, `ictl-protocol`, `ictl-l10n`, `serde_json`, `tokio` với feature `time`, đều `workspace = true`; dev-deps lấy theo những gì các test được copy cần)
- Create: `crates/ictl-behavior/src/lib.rs`: chỉ có module doc. Doc nêu: crate là bản copy tầng quyết định của `ictl-daemon/src/tools/` cho daemon Android; daemon iOS không dùng nó; nguồn gốc từng mục ở `ios-sources.json`; khi script đồng bộ báo, xem diff của bản gốc rồi port hoặc bỏ qua, sau đó chạy `--update`. Trỏ tới spec mục 5.2.
- Create: `crates/ictl-behavior/ios-sources.json` với nội dung `{"items": []}`
- Create: `tests/check_behavior_sync.py`
- Create: `tests/test_check_behavior_sync.py`
- Modify: `Cargo.toml` (members, `[workspace.dependencies]`), `.github/workflows/ci.yml:66` (thêm `ictl-behavior` vào vòng fmt), `Cargo.lock`

**Interfaces:**
- Produces:
  - Manifest `ios-sources.json`: `{"items": [{"source": str, "item": str, "copy": str, "sha256": str}]}`.
    - `source`: đường dẫn file gốc tính từ gốc repo, ví dụ `crates/ictl-daemon/src/tools/observe.rs`.
    - `item`: `"<loại> <tên>"`, tùy chọn thêm `#<n>` để chọn lần xuất hiện thứ n (đếm từ 0) khi tên trùng trong file. Loại là một trong `fn`, `struct`, `enum`, `const`, `static`, `type`, `impl`, `mod`, `trait`. Test copy theo là `fn <tên test>`.
    - `copy`: đường dẫn file copy tính từ `crates/ictl-behavior/`.
    - `sha256`: hex thường, của đoạn văn bản trích ra từ bản gốc.
  - CLI: `python3 tests/check_behavior_sync.py [--root DIR] [--manifest PATH] [--strict] [--update] [--add SOURCE ITEM COPY]`.
    - `--root` mặc định là thư mục cha của `tests/`. `--manifest` mặc định là `<root>/crates/ictl-behavior/ios-sources.json`.
    - Không cờ: mỗi mục có hash khác in một dòng `CHANGED <source> <item> (copy: <copy>)`; mục không tìm thấy, hoặc file gốc không còn, in `MISSING <source> <item> (copy: <copy>)`. Cuối cùng in `xem: git log --oneline -- <source>` cho từng file gốc có báo. Exit 0.
    - Khi biến môi trường `GITHUB_ACTIONS=true`: mỗi báo cáo in thêm `::warning file=<source>::<dòng báo>`.
    - `--strict`: như trên, nhưng exit 1 nếu có ít nhất một báo cáo.
    - `--update`: tính lại hash cho mọi mục tìm thấy và ghi lại manifest. Mục `MISSING` giữ nguyên, được in ra, và exit 1.
    - `--add`: trích mục, thêm vào manifest với hash hiện tại, ghi lại file. Mục không tìm thấy, hoặc đã có trong manifest, thì báo lỗi và exit 1, không ghi.
    - Manifest không đọc được hoặc sai định dạng: exit 2.
  - Manifest ghi ra dạng JSON thụt 2 dấu cách, các mục sắp theo (`source`, `item`), có xuống dòng cuối file, để diff dễ đọc.

Cách trích một mục từ file gốc (signature không quyết định được thuật toán này):
1. Tìm dòng thứ n khớp với:
   - `impl`: `^\s*impl(<[^>]*>)?\s+(\S+\s+for\s+)?<tên>\b`
   - loại khác: `^\s*(pub(\([^)]*\))?\s+)?((const|async|unsafe)\s+)*<loại>\s+<tên>\b`
2. Điểm bắt đầu là dòng đó, mở rộng lên trên qua các dòng liền kề mà sau khoảng trắng bắt đầu bằng `#[` (ví dụ `#[test]`, `#[derive(...)]`). Không lấy doc comment.
3. Từ dòng khớp, quét từng ký tự và theo dõi độ sâu `{}`. Bỏ qua:
   - `//` tới hết dòng, và `/* … */`
   - chuỗi `"…"` (tôn trọng `\`), raw string `r"…"`, `r#"…"#` (số `#` bất kỳ), byte string `b"…"`
   - char literal: `'` theo sau là `\` + một ký tự + … + `'`, hoặc một ký tự + `'`. Trường hợp khác là lifetime, chỉ bỏ qua dấu `'`.
4. Kết thúc khi gặp `}` đưa độ sâu về 0 sau khi đã vào trong `{`, hoặc gặp `;` ở độ sâu 0 trước khi có `{` nào (`const`, `type`, `mod x;`, struct không thân).
5. Đoạn trích là văn bản từ điểm bắt đầu tới ký tự kết thúc, giữ nguyên byte. Hash là SHA-256 của đoạn đó dạng UTF-8.

- [ ] **Step 1: Viết test** trong `tests/test_check_behavior_sync.py`, dùng `unittest` và `tempfile`. Mỗi test dựng một thư mục tạm (không phải git repo, nên cũng kiểm tra Review Focus 5) có `src/a.rs` và một manifest, rồi chạy script bằng `subprocess` với `--root`. Các test:
  - `test_unchanged_source_reports_nothing`: `--add` hai hàm rồi chạy → exit 0, không có dòng `CHANGED`/`MISSING`.
  - `test_a_change_in_a_copied_fn_is_reported`: sửa một ký tự trong thân hàm đã thêm → có dòng `CHANGED src/a.rs fn first`; với `--strict` thì exit 1.
  - `test_a_change_in_another_item_of_the_same_file_is_silent`: sửa hàm không có trong manifest, nằm giữa hai hàm đã thêm → không có báo cáo (Review Focus 2).
  - `test_a_renamed_item_is_reported_missing`: đổi `fn first` thành `fn first_v2` → `MISSING src/a.rs fn first` (Review Focus 3). Xóa file gốc → `MISSING` cho mọi mục của file đó.
  - `test_braces_in_strings_and_chars_do_not_cut_the_body`: hàm gốc chứa `trf!("{} {{x}}", a)`, `'}'`, `'{'`, `r#"}"#`, `"\"}"`, một lifetime `&'a str`, và dòng cuối là `let tail = 1;`. Sửa `tail = 1` thành `tail = 2` → `CHANGED`. Sửa hàm ngay sau nó → không báo (Review Focus 4).
  - `test_the_attribute_above_an_item_is_part_of_it`: đổi `#[test]` phía trên một test đã thêm thành `#[ignore]` → `CHANGED`.
  - `test_nth_selects_a_repeated_name`: hai `fn key` trong hai `impl` khác nhau; `--add` với `fn key#1`; sửa `fn key` thứ nhất → không báo; sửa cái thứ hai → `CHANGED`.
  - `test_update_rewrites_hashes`: sau khi có `CHANGED`, chạy `--update` → exit 0; chạy lại không cờ → không báo.
  - `test_add_refuses_an_unknown_or_duplicate_item`: `--add` một tên không có → exit 1, manifest không đổi. `--add` một mục đã có → exit 1.
  - `test_github_actions_warning_lines`: với `GITHUB_ACTIONS=true`, một mục `CHANGED` in ra dòng bắt đầu bằng `::warning file=src/a.rs::`.
  - `test_a_bad_manifest_exits_2`.

  Cuối file: `if __name__ == "__main__": unittest.main()`.
- [ ] **Step 2: Chạy và xác nhận test fail.** `python3 tests/test_check_behavior_sync.py` → FAIL (script chưa có).
- [ ] **Step 3: Viết `tests/check_behavior_sync.py`** theo phần Interfaces và thuật toán trích ở trên. Chỉ dùng thư viện chuẩn.
- [ ] **Step 4: Chạy lại.** `python3 tests/test_check_behavior_sync.py` → PASS.
- [ ] **Step 5: Tạo crate và đăng ký vào workspace.**
  - `cargo build -p ictl-behavior` → build được.
  - `git diff Cargo.lock` → chỉ thêm khối `[[package]] name = "ictl-behavior"`, không dòng `version` nào khác đổi.
  - `python3 tests/check_behavior_sync.py --strict` → exit 0 (manifest rỗng).
  - Kiểm tra ranh giới iOS (lệnh ở đầu phần B) → exit 0.
- [ ] **Step 6: Commit.**
```bash
git add crates/ictl-behavior Cargo.toml Cargo.lock .github/workflows/ci.yml tests/check_behavior_sync.py tests/test_check_behavior_sync.py
git commit -m "feat(behavior): ictl-behavior crate and a sync check against its iOS originals"
```

### Task B2: Copy selector và settle

**Files:**
- Create: `crates/ictl-behavior/src/selector.rs`: copy `ui_selector`, `describe_selector` từ `crates/ictl-daemon/src/tools/mod.rs` (khoảng dòng 66–104)
- Create: `crates/ictl-behavior/src/settle.rs`: copy từ
  - `tools/mod.rs`: `STILL_TOLERANCE`, `VISUAL_SETTLE_BELOW`, `VISUAL_STILL`, `LOCAL_MOTION`, cùng test `screen_change_is_judged_by_tree_then_picture` và `the_same_action_leaving_the_screen_unchanged_is_counted`
  - `tools/observe.rs` (khoảng dòng 675–800): `Seen` (struct và `impl`), `SEEN_FRESH`, `Change`, `compare`, `change_text`, `Repeats` (struct và `impl`), `repeat_text`
  - `tools/feed_settle.rs` (khoảng dòng 27–110): `FEED_STILL_WINDOW`, `TRACKER_SAMPLE_STEP`, `Verdict`, `FeedTracker` (struct và `impl`), cùng các test thuần `tracker_*`
- Modify: `crates/ictl-behavior/src/lib.rs` (`pub mod selector; pub mod settle;`), `crates/ictl-behavior/ios-sources.json`

**Interfaces:**
- Consumes: `check_behavior_sync.py --add` (Task B1).
- Produces (đều `pub`, signature như bản gốc):
  - `ui_selector(text, &ElementSelector) -> Selector`, `describe_selector(text, &ElementSelector) -> String`
  - `Seen { pub tree, pub thumb }` với `saw_tree`, `saw_thumb`, `take_fresh`
  - `Change`, `compare(&Seen, Option<&Tree>, Option<&[u8]>) -> Change`, `change_text(Change) -> String`
  - `Repeats::{start(&mut self, &Request), settled(&mut self, Change) -> u32}`, `repeat_text(u32) -> String`
  - `FeedTracker::{new(Duration), reset, push(Instant, &[u8]) -> Verdict}`, `Verdict`
  - các hằng số kể trên

- [ ] **Step 1: Viết test khóa chữ** vào `settle.rs` (Review Focus 1). Chạy với `ictl_l10n` ở tiếng Anh, theo cách các test hiện có trong `observe.rs` làm. Chuỗi mong đợi lấy **từ nhánh tiếng Anh trong file gốc**; nếu khác các chuỗi dưới đây thì theo file gốc:
```rust
#[test]
fn change_text_matches_the_ios_daemon() {
    assert_eq!(change_text(Change::Changed), "; the screen changed since before the action");
    assert_eq!(change_text(Change::Unknown), "");
    assert!(repeat_text(1).is_empty());
    assert!(repeat_text(3).starts_with("; this exact action has now left the screen unchanged 3 times in a row"));
}
```
- [ ] **Step 2: Chạy và xác nhận test fail.** `cargo test -p ictl-behavior change_text` → FAIL (chưa có code).
- [ ] **Step 3: Copy code và test.** Sửa `use` cho tới khi `cargo build -p ictl-behavior` được.
- [ ] **Step 4: Ghi nguồn gốc.** Với mỗi mục ở phần Files, chạy `python3 tests/check_behavior_sync.py --add <source> "<loại> <tên>" <copy>`. Ví dụ: `--add crates/ictl-daemon/src/tools/observe.rs "fn compare" src/settle.rs`. Struct và `impl` của nó là hai mục riêng.
- [ ] **Step 5: Chạy kiểm tra.**
  - `cargo test -p ictl-behavior` → PASS, gồm test đã copy và test khóa chữ.
  - Số test copy bằng số test gốc: so `cargo test -p ictl-behavior -- --list` với các tên test liệt kê ở phần Files.
  - `cargo clippy --workspace --all-targets --all-features --locked -- -D warnings` → sạch.
  - Hai kiểm tra ở đầu phần B → exit 0.
- [ ] **Step 6: Commit.**
```bash
git add crates/ictl-behavior
git commit -m "feat(behavior): copy selector and settle decisions from the iOS daemon"
```

### Task B3: Copy wait và các ghi chú màn hình

**Files:**
- Create: `crates/ictl-behavior/src/wait.rs`: copy từ `tools/observe.rs` (khoảng dòng 425–535) `wait_interrupted`, `wait_match`, `Waited` (enum và `impl`), `wait_timeout`, `wait_locked`, cùng test trong `mod wait_tests`
- Create: `crates/ictl-behavior/src/notes.rs`: copy từ `tools/observe.rs` `middle_is_empty`, `no_elements_text`, `element_data`, `alert_msg`, `blocking`, `incomplete_note`, `alert_note`, cùng test liên quan (ví dụ `incomplete_note_reports_each_native_ax_cutoff_reason`, `no_match_with_filter_names_the_filter`)
- Modify: `crates/ictl-behavior/src/lib.rs`, `crates/ictl-behavior/ios-sources.json`

**Interfaces:**
- Produces:
  - `wait_match(&Tree, Selector, &str, bool, Duration) -> Option<String>`
  - `Waited::{NotAppeared, Present, Unread, Covered}`, `Waited::after(&Tree, Selector, bool) -> Waited`
  - `wait_timeout(&str, bool, Duration, Waited) -> String`, `wait_interrupted(&str, Duration) -> String`, `wait_locked() -> String`. Bản gốc trả `Error`; bản copy trả `String` cùng chữ.
  - `middle_is_empty(&Tree, f64) -> bool`, `no_elements_text(&str, usize) -> String`, `element_data(&Element) -> ElementData`, `alert_msg(&str) -> String`, `blocking(&str) -> String`, `incomplete_note(&Tree) -> Option<String>`, `alert_note(&Tree) -> String`

- [ ] **Step 1: Viết test khóa chữ** vào `wait.rs`. Chuỗi mong đợi lấy từ nhánh tiếng Anh trong file gốc:
```rust
#[test]
fn wait_texts_match_the_ios_daemon() {
    let t = Duration::from_secs(5);
    assert_eq!(wait_timeout("OK", false, t, Waited::NotAppeared),
        "No element containing \"OK\" appeared within 5 s; take a screenshot to look at the screen");
    assert_eq!(wait_timeout("OK", false, t, Waited::Present),
        "\"OK\" did not disappear within 5.0 s; take a screenshot");
    assert_eq!(wait_locked(),
        "The phone locked while waiting, so disappearance can't be confirmed; wait again once it is unlocked");
}
```
- [ ] **Step 2: Chạy và xác nhận test fail.** `cargo test -p ictl-behavior wait_texts` → FAIL.
- [ ] **Step 3: Copy code và test.** Những test gốc kiểm tra `Error` thì sửa phép so sang `String`, giữ nguyên chuỗi mong đợi.
- [ ] **Step 4: Ghi nguồn gốc** từng mục bằng `--add`, như Task B2.
- [ ] **Step 5: Chạy kiểm tra** như Task B2 Step 5.
- [ ] **Step 6: Commit.**
```bash
git add crates/ictl-behavior
git commit -m "feat(behavior): copy wait and screen notes from the iOS daemon"
```

### Task B4: Copy phần quyết định của scroll_collect

**Files:**
- Create: `crates/ictl-behavior/src/scroll.rs`: copy từ `crates/ictl-daemon/src/tools/scroll.rs` (khoảng dòng 110–270) `unchanged_viewport`, `stop_reason`, `visible_page`, `row_y`, `visible_match`, `key`, `new_rows`, `overlap_rows`, `without_still_column`, cùng toàn bộ test trong `mod tests` (dòng 270 trở đi)
- Không copy: `impl Daemon { scroll_collect }`. Đó là tầng điều phối, giai đoạn 2 viết bản Android trên trait `Surface`.
- Modify: `crates/ictl-behavior/src/lib.rs`, `crates/ictl-behavior/ios-sources.json`

**Interfaces:**
- Produces: `pub fn unchanged_viewport(&Tree, &Tree) -> bool`, `pub fn stop_reason(bool, bool, bool, bool) -> Option<ScrollStop>`, `pub fn visible_page(&Tree, bool) -> Vec<&Element>`, `pub fn visible_match<'a>(&[&'a Element], &str) -> Option<&'a Element>`, `pub fn new_rows<'a>(&[&Element], &[&'a Element]) -> Vec<&'a Element>`, `pub fn overlap_rows<'a>(…) -> Vec<&'a Element>`. Helper còn lại để private.

- [ ] **Step 1: Copy code và test.** Không thêm test mới: bộ test gốc (`overlap_preserves_…`, `rows_are_matched_…`, `a_covered_row_cannot_stop_the_search`, …) đi theo code và là bằng chứng.
- [ ] **Step 2: Ghi nguồn gốc.** Mỗi hàm là một mục. `mod tests` ghi thành một mục `mod tests`, để test gốc nào đổi cũng được báo.
- [ ] **Step 3: Chạy kiểm tra.**
  - `cargo test -p ictl-behavior scroll` → PASS. Số test bằng `cargo test -p ictl-daemon tools::scroll -- --list` trên `main`.
  - Clippy và hai kiểm tra ở đầu phần B như Task B2 Step 5.
- [ ] **Step 4: Commit.**
```bash
git add crates/ictl-behavior
git commit -m "feat(behavior): copy scroll-collect decisions from the iOS daemon"
```

### Task B5: Copy phần quyết định của tap theo chữ

**Files:**
- Create: `crates/ictl-behavior/src/target.rs`: copy từ `crates/ictl-daemon/src/tools/input/search.rs` `SEARCH_SWIPE_SECONDS`, `TARGET_REST_GAP`, `TARGET_REST_MAX`, `target_place`, `target_at_rest`, `reachable_in`, `reachable`, `reachable_exact`, `search_stroke`, `TargetDrift`, `target_context_drift`, cùng test liên quan (`a_scroll_search_stops_only_on_an_exact_match` và `a_search_scroll_is_a_short_vertical_stroke_in_the_middle` trong `tools/mod.rs`, và test trong `search.rs`)
- Không copy: `ref_of` và các phần dùng `ictl_ax::node::ElementRef`. Đó là cơ chế `LastRead` riêng của iOS native; giai đoạn 2 quyết định Android có cần tương đương không.
- Modify: `crates/ictl-behavior/src/lib.rs`, `crates/ictl-behavior/ios-sources.json`

**Interfaces:**
- Produces:
  - `target_place(&Tree, Selector, usize) -> Option<((i64, i64), (i64, i64))>`
  - `async fn target_at_rest(Tree, (Selector, usize), (Duration, Duration), impl AsyncFnMut() -> Option<Tree>) -> Tree`
  - `reachable(&Tree, Selector, usize) -> bool`, `reachable_exact(&Tree, Selector, usize) -> bool`
  - `search_stroke(f64, f64, bool) -> ((f64, f64), (f64, f64))`
  - `target_context_drift(…) -> Option<TargetDrift>`, signature như bản gốc

- [ ] **Step 1: Copy code và test.** Nếu một mục kéo theo `ElementRef` hay kiểu khác của `ictl-ax`, dừng lại và báo: không thêm `ictl-ax` làm dependency của `ictl-behavior`.
- [ ] **Step 2: Ghi nguồn gốc** từng mục bằng `--add`.
- [ ] **Step 3: Chạy kiểm tra** như Task B2 Step 5.
- [ ] **Step 4: Commit.**
```bash
git add crates/ictl-behavior
git commit -m "feat(behavior): copy tap-by-text target decisions from the iOS daemon"
```

### Task B6: CI, tài liệu, kiểm tra khói trên iPhone

**Files:**
- Modify: `.github/workflows/ci.yml`, job `rust`: thêm bước sau "Regression cases name existing tests":
  - `python3 tests/test_check_behavior_sync.py` (unit test của script)
  - `python3 tests/check_behavior_sync.py` (chỉ cảnh báo; đặt tên bước "ictl-behavior copies vs iOS originals (warning only)")
- Create: `.github/workflows/ios-boundary.yml`
- Modify: `CONTRIBUTING.md`, `docs/decisions.md`, `docs/architecture.md`

**Interfaces:**
- `ios-boundary.yml` là workflow riêng, để thêm sự kiện nhãn mà không chạy lại cả CI:
  - `on: pull_request` với `types: [opened, synchronize, reopened, labeled, unlabeled]`
  - Một job, bỏ qua khi PR có nhãn `ios-change`. Dùng nhãn này cho PR kéo cập nhật từ upstream, hoặc PR rơi vào ngoại lệ của spec mục 5.0.
  - `actions/checkout@v7` với `fetch-depth: 0` (Review Focus 5).
  - Chạy `git diff --quiet origin/${{ github.base_ref }}...HEAD -- <8 đường dẫn iOS>`. Khác 0 thì in `git diff --stat` của các đường dẫn đó, một dòng `::error::` giải thích (đường dẫn iOS bị đổi; nếu có chủ đích thì gắn nhãn `ios-change`), rồi exit 1.

- [ ] **Step 1: Sửa `ci.yml` và tạo `ios-boundary.yml`.** Kiểm tra cú pháp YAML bằng `python3 -c "import yaml"` nếu có PyYAML; nếu không, bằng `actionlint` nếu có; nếu không có cả hai, đọc lại bằng mắt và ghi chú trong PR.
- [ ] **Step 2: Thử bước ranh giới cục bộ.** Trên branch, `git diff --quiet main...HEAD -- <8 đường dẫn iOS>` → exit 0. Sửa tạm một comment trong `crates/ictl-daemon/src/lib.rs` (không commit), chạy `git diff --quiet main -- crates/ictl-daemon` → exit 1. Sau đó `git checkout -- crates/ictl-daemon/src/lib.rs` để bỏ sửa tạm.
- [ ] **Step 3: Viết tài liệu.**
  - `CONTRIBUTING.md`: thêm một mục ngắn "ictl-behavior và bản gốc iOS". Nội dung:
    - `crates/ictl-behavior` là bản copy cho Android. Daemon iOS không dùng nó.
    - Khi CI hoặc `python3 tests/check_behavior_sync.py` báo `CHANGED`/`MISSING`: xem diff bản gốc, port sang `ictl-behavior` nếu quy tắc hành vi đổi, rồi chạy `--update` và commit manifest.
    - Thay đổi cho Android không được sửa các đường dẫn iOS. Ngoại lệ và nhãn `ios-change` theo spec mục 5.0.
  - `docs/decisions.md`: thêm D29 "Android: daemon riêng, không đụng code iOS, tầng quyết định là bản copy có kiểm tra đồng bộ (2026-12-19)", theo đúng định dạng các mục D hiện có (bối cảnh, quyết định, lý do, đánh đổi, khi nào xem lại). Lý do gồm: an toàn cho iPhone đang chạy, và kéo cập nhật iOS từ upstream không conflict. Khi nào xem lại: khi Android đã ổn định và muốn gộp hai bản. Trỏ tới spec.
  - `docs/architecture.md`: thêm `ictl-behavior` vào phần liệt kê crate, ghi rõ "chỉ daemon Android dùng".
- [ ] **Step 4: Chạy kiểm tra offline.**
  - `python3 tests/check_regression_cases.py` → exit 0.
  - `python3 tests/test_check_behavior_sync.py` → PASS.
  - `python3 tests/check_behavior_sync.py --strict` → exit 0.
- [ ] **Step 5: Kiểm tra khói trên iPhone.** `python3 tests/device/run.py` trên iPhone thật, build từ branch → PASS. Nếu không có iPhone lúc này, ghi rõ trong PR là chưa chạy.
- [ ] **Step 6: Commit.**
```bash
git add .github/workflows/ci.yml .github/workflows/ios-boundary.yml CONTRIBUTING.md docs/decisions.md docs/architecture.md
git commit -m "ci: guard iOS paths and warn when ictl-behavior's iOS originals change; D29"
```

---

## Sau plan này

Khi phần A đã được duyệt và phần B đã merge, viết plan cho giai đoạn 2–4. Đầu vào là báo cáo spike. Plan đó sẽ gồm:
- Giai đoạn 2:
  - Trait `Surface` và tầng điều phối trong `ictl-behavior`.
  - `ictl-android`: adb client, client agent, ánh xạ cây UI sang `ictl_ui::Tree` với heuristic Android, quy đổi dp, `OemProfile`.
- Giai đoạn 3:
  - `ictl-android-daemon`: máy trạng thái, lease riêng trong `android-devices/`, registry riêng `instances-android/`, restricted mode riêng, chặn theo task.
  - Phần thêm vào crate dùng chung: `Platform`, `ICTL_PLATFORM` trong lệnh `daemon`, `instance add --platform`, tên instance duy nhất trên cả hai registry.
  - MCP: hướng dẫn theo nền tảng; `back`/`recents` bị chặn ở MCP với instance iOS.
  - Job CI emulator.
- Giai đoạn 4: `doctor` cho Android, Wi-Fi, unlock; kiểm chứng trên Pixel 5 và Samsung.
