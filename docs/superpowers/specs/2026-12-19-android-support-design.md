# Thiết kế: hỗ trợ thiết bị Android (máy thật và emulator)

- Ngày: 2026-12-19
- Trạng thái: bản nháp chờ duyệt
- Phạm vi: mở rộng `iphone-control` để agent điều khiển Android với cùng hợp đồng và hành vi như iPhone hiện nay

## 1. Mục đích

Người dùng cần **agent QA app trên Android**, cả máy thật lẫn emulator, theo cùng cách agent đang QA app trên iPhone: cùng tool MCP, cùng ngữ nghĩa kết quả, cùng các đảm bảo an toàn (người dùng giữ quyền điều khiển, không thao tác nhầm máy, không gửi lại input đã gửi). Một prompt hay skill QA viết cho iPhone phải dùng được cho Android mà chỉ cần đổi phần đặc thù của app (tên nút, package).

"Cùng hành vi" ở đây nghĩa là cùng **hợp đồng**: tên tool, tham số, ngữ nghĩa trả về, các đảm bảo. Không có nghĩa là cùng cơ chế bên dưới.

## 2. Mục tiêu, ngoài phạm vi, phản mục tiêu

**Mục tiêu**
- Một instance daemon điều khiển một thiết bị Android: máy thật qua USB hoặc Wi-Fi, hoặc emulator.
- 18 tool MCP cốt lõi chạy trên Android với cùng tên và tham số. Mức tương thích từng tool ở mục 6.
- Hành vi dành cho agent giống iOS: `then=` chờ màn hình ổn định, `tap_element` theo chữ, `wait_for`, `scroll_collect`, `iphone_batch`, đọc lại chữ đã gõ, báo hộp thoại hệ thống đang chắn, ngữ nghĩa `Delivery`/`FailureStage`, tự mở khóa.
- Task control (`ictl-tasks`: pause, takeover, confirm) chạy nguyên vẹn.
- Chạy không người trông ở mức tương đương iOS: tự phục hồi khi rút/cắm cáp, khi adb server restart, khi agent trên máy chết; có thông báo và `doctor`.
- Test parity tự động trên emulator trong CI.

**Ngoài phạm vi (bản này)**
- Một phiên MCP điều khiển cả iPhone và Android. Đã chốt: mỗi phiên một nền tảng. Nếu cần sẽ làm sau thành một lớp riêng.
- Quản lý vòng đời AVD (tạo, boot, tắt, snapshot). Người dùng tự chạy emulator; daemon chỉ gắn vào.
- Android dưới 11 (API 30), Android TV, Wear OS, ChromeOS, HarmonyOS NEXT.
- Kiểm chứng trên máy thật cho Xiaomi, Oppo/Realme/OnePlus, Vivo (mức 2, mục 7). Để cho dự án tiếp theo khi có máy. Kiến trúc `OemProfile` vẫn nằm trong bản này.
- Viết lại daemon iOS. Code iOS chỉ đổi khi chuyển sang crate dùng chung (mục 4) hoặc khi kiểu dữ liệu chung đổi.

**Phản mục tiêu** (chạy được nhưng vẫn coi là hỏng)
- Bất kỳ hồi quy nào trên iPhone: hành vi, độ trễ (`tests/device/compare.py`), regression case.
- Daemon Android thao tác nhầm thiết bị, kể cả khi serial đổi (Wi-Fi, emulator đổi cổng).
- Hai nền tảng lệch hành vi vì logic settle, wait, tap theo chữ bị copy thành hai bản.
- Đổi tên hoặc đổi ngữ nghĩa tool đang có (vi phạm D10).
- Agent phải viết prompt khác nhau cho từng nền tảng chỉ vì tọa độ, `kind`, hay định dạng trả về khác nhau.

## 3. Ràng buộc từ repo

- **D2, D19:** daemon độc quyền thiết bị, mỗi thiết bị một instance. **D11:** đã chọn máy thì không tự đổi máy.
- **D5:** dùng daemon hệ thống. Với Android là `adb server`, không bundle `adb`.
- **D9:** khóa đúng phiên bản mọi dependency. **D12:** chuỗi hiển thị song ngữ qua `ictl_l10n::tr!`/`trf!`.
- **D10:** chỉ mở rộng tương thích ngược.
- Host: Linux (x86_64, arm64) và macOS.
- Fork cá nhân `antran-qe/iphone-control`, không đưa lên upstream. Nhưng vẫn giữ các quy ước của repo (D-numbers, regression cases, Required tests) để code dễ đọc và dễ đồng bộ với upstream về sau.
- Mỗi PR phải qua "Required tests" trong `CONTRIBUTING.md`. Regression case mới ghi vào `docs/dev/regression-cases.md`. Quyết định kiến trúc ghi vào `docs/decisions.md`.

## 4. Các hướng đã cân nhắc

| Hướng | Mô tả | Đánh đổi |
|---|---|---|
| A | Thêm `Route::Android` vào `ictl-daemon` | Diff ban đầu nhỏ và compiler ép đủ nhánh. Nhưng `ConnectionState` giữ thẳng `ictl_device::Device`, còn supervise/switch/wifi đều là vòng đời iOS. Android sẽ chen điều kiện vào khoảng 30 file. |
| B | Trait `PlatformDriver`, viết lại daemon thành generic | Sạch nhất, nhưng động vào lõi 37k dòng của sản phẩm đang chạy. Rủi ro hồi quy cao và lâu mới có gì chạy được. |
| C | Daemon Android riêng, cùng protocol | Không đụng iOS. Nhưng nếu copy lớp `tools/` thì hai nền tảng lệch dần. |
| **C+ (đã chọn)** | C cộng hai crate dùng chung: `ictl-runtime` và `ictl-behavior` | Android dùng lớp chung từ ngày đầu. iOS chuyển dần sang khi có dịp, tức đi về B mà không đặt iPhone vào rủi ro. |

C+ là lựa chọn của người viết (người dùng giao phần "cách làm"). Lý do: D19 đã cho phép "một daemon một thiết bị", và hợp đồng MCP đã ổn định.

Đính chính sau builder check: `claim` là tập method trên `Daemon`/`Inner` (dùng `conn`, `hidmark`, `devices`, `machine::DeviceState`, `registry`); `admission` phụ thuộc `core::conn::GateAdvanceToken`; phần chặn theo task nằm trong `core/dispatch.rs`. Những phần này **không** tách ra được nếu không refactor lõi iOS, nên `ictl-runtime` chỉ gồm những gì thật sự độc lập (mục 5.2). Thiết bị Android và iOS không bao giờ trùng id, nên không cần một bản claim chung để hai daemon khỏi tranh nhau một máy.

## 5. Thiết kế

### 5.1 Process model và instance

```
Agent ──stdio──> iphone-control mcp ──Unix socket──> daemon (platform=android) ──adb server──> máy / emulator
                 (không đổi)          (ictl-protocol, không đổi)
```

- Cùng một binary `iphone-control`. Lệnh `daemon` đọc `ICTL_PLATFORM` (`ios` là mặc định, hoặc `android`) và chạy `ictl_daemon` hoặc `ictl_android_daemon`.
- `instance add <tên> --platform android --device <id>` ghi `ICTL_PLATFORM=android` vào file env của instance. Thêm `ICTL_PLATFORM` vào `MANAGED` ở `crates/ictl-protocol/src/instance.rs`.
- Danh tính thiết bị dùng lại biến `IPHONE_UDID`, để không phá file instance, service hay script đang có. Với Android, giá trị là device id ở mục 5.3.
- Instance mặc định là iOS nếu không đặt gì. Nó cũng có thể là Android: đặt `ICTL_PLATFORM=android` trong file env của instance mặc định. Khi đó một máy QA chỉ có Android vẫn dùng `iphone-control mcp` không cần tên instance. `setup` hỏi nền tảng ở bước đầu.
- Registry lọc theo nền tảng. "Restricted mode" của instance mặc định (`claim.rs` `restricted_scan`) chỉ tính các instance có tên **cùng nền tảng**. Thêm một instance Android không được làm thay đổi hành vi của instance iOS mặc định, và ngược lại.
- Viewer, `task run` và `mcp --url` nói cùng protocol nên chạy được với instance Android mà không cần đổi, trừ phần video (mục 5.13).

### 5.2 Bố cục crate

| Crate | Vai trò | Phụ thuộc |
|---|---|---|
| `ictl-types` (sửa) | Thêm `Platform { Ios, Android }`. `DeviceInfo` thêm `platform`, `model`, `os_version`, `sdk: Option<u32>`, và `emulator: bool` (đều `#[serde(default)]`). `Link` thêm `Tcp` (adb qua Wi-Fi) và `Emulator`. | serde |
| `ictl-runtime` (mới, nhỏ) | Chỉ những phần không phụ thuộc `Daemon`/`Inner`: file lock và nội dung của lease, hàm mã hóa device id thành tên file (mục 5.3), và phần định dạng thông báo của `notify`. Builder xác định thêm trong giai đoạn 1 theo đúng tiêu chí này: không kéo theo `core`. `claim`, `admission` và phần chặn theo task trong `dispatch.rs` **ở lại** `ictl-daemon`. Daemon Android tự viết bản của mình, gọi thẳng `ictl_tasks::Tasks::admit`. | ictl-types, ictl-protocol, ictl-fs, ictl-l10n |
| `ictl-behavior` (mới) | Hai tầng. **Tầng quyết định** gồm hàm thuần, không I/O: so sánh hai cây hoặc hai khung hình để quyết định đã ổn định chưa, `wait_match`, tìm element theo selector, chọn điểm chạm né vùng bị che, lập kế hoạch cuộn tìm và gộp kết quả `scroll_collect`, quy tắc dùng `LastRead`, chính sách báo alert, phân loại `Delivery`/`FailureStage`. **Tầng điều phối** là vòng lặp generic trên trait `Surface`: đọc, chờ, chạm, đọc lại. | ictl-ui, ictl-imaging, ictl-protocol |
| `ictl-ui` (sửa) | Thêm `Profile { Ios, Android }` cho `Tree::of`. Heuristic iOS (widget, status bar, keypad khóa màn hình) chỉ chạy với profile `Ios`. Profile `Android` có heuristic riêng ở mục 5.6. | — |
| `ictl-android` (mới) | Client adb server, client UiAutomator2, đường shell, đọc thông tin thiết bị, chuyển đổi tọa độ. Là thư viện, không có state machine. | ictl-types, ictl-ui |
| `ictl-android-daemon` (mới) | Vòng đời kết nối, supervise agent, dispatch `Request` sang `ictl-behavior`, unlock, `doctor`, Wi-Fi. | các crate trên |
| `ictl-daemon` (iOS) | Dùng `ictl-runtime` cho lease. Ở giai đoạn 2, **bắt buộc** chuyển sang gọi tầng quyết định của `ictl-behavior`, thay cho bản đang nằm trong `tools/`. Đây là các hàm thuần, có unit test, và phải qua `compare.py`. Tầng điều phối của iOS (WDA, native HID, `feed_settle` đọc luồng HEVC) **giữ nguyên** ở bản này. | — |

Quy tắc chống lệch (lựa chọn của người viết, giải quyết câu hỏi "copy hay tách"): mỗi **quy tắc hành vi**, tức "khi nào coi là ổn định", "chạm vào đâu", "khi nào báo alert", "input đã gửi thì có được chạy lại không", chỉ có một bản, nằm trong tầng quyết định của `ictl-behavior`, và cả hai nền tảng gọi nó. Vòng lặp I/O thì mỗi nền tảng có bản riêng; chỗ này chấp nhận trùng vì nó mỏng và phụ thuộc thiết bị. Từ khi giai đoạn 2 xong, PR nào đổi một quy tắc hành vi (kiểu #397/#402) phải sửa trong `ictl-behavior`, không sửa trong `tools/` của iOS. Ghi quy tắc này vào `CONTRIBUTING.md`.

Trait `Surface` gồm khoảng các hàm sau; builder có thể chỉnh:

```rust
trait Surface {
    async fn display(&mut self) -> Result<Display>;          // kích thước theo dp, hướng xoay, id
    async fn read_tree(&mut self, opts: ReadOpts) -> Result<ictl_ui::Source>;
    async fn screenshot(&mut self, region: Option<ImageRegion>) -> Result<Image>;
    async fn tap(&mut self, p: Point, count: u32) -> Result<Delivery>;
    async fn swipe(&mut self, from: Point, to: Point, secs: f64, hold: f64) -> Result<Delivery>;
    async fn long_press(&mut self, p: Point, secs: f64) -> Result<Delivery>;
    async fn type_text(&mut self, t: &str, mode: TypeMode) -> Result<Delivery>;
    async fn key(&mut self, k: Key) -> Result<Delivery>;
    async fn foreground_app(&mut self) -> Result<Option<AppRef>>;
}
```

`ictl-behavior` không biết nó đang chạy iOS hay Android.

### 5.3 Danh tính thiết bị (đảm bảo D11)

- **Máy thật:** id = `getprop ro.serialno`. Cùng một máy xuất hiện dưới serial USB, `ip:port`, hoặc `adb-…._adb-tls-connect._tcp` đều quy về cùng id. Gộp endpoint theo id, giống `merge_endpoints` ở `devices.rs`, và ưu tiên USB.
- **Emulator:** id = `emulator:<tên AVD>`, lấy bằng `adb -s emulator-N emu avd name`. Serial `emulator-5554` **không bao giờ** dùng làm id.
- Hai emulator chạy cùng một AVD (`-read-only`) thì báo lỗi "không xác định được", không chọn bừa.
- Tên file lease hiện chỉ chấp nhận chữ, số và gạch ngang (`lease.rs:128`). Thêm hàm mã hóa id thành tên file an toàn: thay `:` và `/`, và kèm hash khi bị biến đổi. Hàm này dùng chung cho cả hai nền tảng.
- Chọn thiết bị theo `IPHONE_UDID` hoặc `select`. Thiết bị chưa cắm thì báo offline, không đổi sang máy khác.

### 5.4 Đường điều khiển

Tương ứng với `Route` của iOS (`core.rs:845`), mỗi hành động phải `match` đủ mọi nhánh:

```rust
enum AndroidRoute<'a> {
    Agent { client: &'a mut U2Client },  // đường chính: UiAutomator2 server trên máy
    Shell,                               // agent chết hoặc chưa lên: adb shell (screencap, input, am, pm)
    Unavailable,                         // không có transport (offline, unauthorized)
}
```

- **Agent:** `appium-uiautomator2-server` (Apache-2.0), hai APK (server và test). Khởi động bằng `am instrument -w …`, cổng 6790 trên máy, nối qua `adb forward` (hoặc `host:transport` + `tcp:6790`; không mở cổng trên host, theo tinh thần D3). Cấu hình `waitForIdleTimeout=0`, `waitForSelectorTimeout=0`, và `compressedLayoutHierarchy` để hợp với settle của mình.
- **Shell:** giữ một phiên `adb shell` dài cho `input`, dùng `exec-out screencap` cho ảnh. Đường này **không đọc được cây UI một cách đáng tin**, nên các tool cần cây UI trả lỗi giống `wda_unavailable` bên iOS, kèm lời giải thích song ngữ.
- Quy tắc không gửi lại: input nào đã `Sent` qua Agent mà timeout hoặc mất kết nối thì **không** chạy lại qua Shell. Giống `WdaError::Timeout`/`Interrupted`.

Lựa chọn của người viết: dùng UiAutomator2 server có sẵn thay vì tự viết AccessibilityService. Nó đã được kiểm chứng rộng rãi, có `setText` Unicode, và có API HTTP giống WDA. Chỉ tự viết khi spike (mục 8) cho thấy nó không đủ.

### 5.5 Tọa độ

- Mọi tọa độ trong protocol tính theo **dp**: `dp = px / (density / 160)`. Density đọc từ `wm density`, có tính override.
- Ảnh chụp downscale về kích thước dp, để "pixel của ảnh = point". Hợp đồng này nằm trong hướng dẫn MCP và `ImageGeometry` nên giữ nguyên.
- Các ngưỡng trong `ictl-behavior` (`STILL_TOLERANCE`, khoảng cách cuộn…) dùng chung, không nhân hệ số.
- Tọa độ của uiautomator và `input` đã theo hướng xoay hiện tại, nên không cần chuyển về portrait như HID của iOS. `DisplayGeometry.id` đổi khi xoay hoặc khi đổi density, để làm mất hiệu lực tọa độ cũ.

### 5.6 Cây UI

Ánh xạ node của uiautomator sang `ictl_ui::Node`:

| `Node` | Lấy từ Android |
|---|---|
| `kind` | `class` đã chuẩn hóa (bảng dưới) |
| `label` | `content-desc`, nếu rỗng thì `text` |
| `name` | `resource-id`, bỏ tiền tố `package:id/` |
| `value` | `text` khi là ô nhập; trạng thái `checked`/`selected` của switch hoặc checkbox, viết như iOS (`1`/`0`) |
| `frame` | `bounds` đổi sang dp |

Chuẩn hóa `kind` để `selector.kind` và prompt dùng chung được:

| Android | `kind` |
|---|---|
| `Button`, `ImageButton`, node `clickable` có chữ mà không có class rõ ràng | `Button` |
| `TextView` | `StaticText` |
| `EditText`, `AutoCompleteTextView` | `TextField` (có `password=true` thì `SecureTextField`) |
| `CheckBox` | `CheckBox` |
| `Switch`, `ToggleButton` | `Switch` |
| `ImageView` | `Image` |
| `RecyclerView`, `ListView`, `ScrollView` | `ScrollView` (dùng làm vùng cuộn) |
| `WebView` | `WebView` |
| Compose: node không có class nhưng có semantics | suy ra từ `clickable`/`scrollable`/`text`/`checkable` |

`class` gốc vẫn giữ trong một trường phụ, để builder dùng cho heuristic.

Heuristic của profile `Android`:
- Bỏ status bar và navigation bar (`com.android.systemui`) khỏi kết quả.
- Bỏ container không chữ, và layout phủ toàn màn hình.
- Xác định vùng cuộn qua `scrollable=true`.
- Tính lớp hiển thị (vùng bị che) theo thứ tự cửa sổ: dialog và IME ở trên app.

Fixtures XML thật (máy thật, emulator, Compose, WebView) đưa vào `crates/ictl-ui/tests/fixtures/android/`.

### 5.7 Gõ chữ

- **Agent:** nếu có node đang focus và nhận `ACTION_SET_TEXT`, thì `TypeText` = đọc chữ hiện có + nối thêm + `setText`. `ReplaceText` = `setText` thẳng. `submit=true` gửi `KEYCODE_ENTER`, hoặc IME action nếu ô nhập có khai báo.
- Không có node focus: trả lỗi `Preflight` "không có ô nhập nào đang focus", và không gõ gì. Tương đương regression case #32.
- Node không nhận `setText` (custom view, game, một số WebView): fallback sang `input text` nếu chữ toàn ASCII. Nếu có ký tự ngoài ASCII thì trả lỗi rõ ràng. Không âm thầm gõ thiếu.
- Đọc lại chữ đã gõ (`field_verified`) bằng cách đọc node sau khi gõ, giống iOS. Ô mật khẩu thì không đọc lại, chỉ báo `Sent`. Chữ bí mật được che trong log, theo #400.

### 5.8 Khóa và mở khóa

- Trạng thái khóa: kết hợp `dumpsys window` (`isKeyguardShowing`/`mDreamingLockscreen`, khác nhau theo API) với package foreground là SystemUI keyguard. Không chắc thì coi là "không chắc", giống `uncertain` bên iOS.
- Mở khóa (chỉ khi người dùng đã cấu hình mã, mặc định tắt theo D8): `KEYCODE_WAKEUP` → vuốt lên → gõ PIN hoặc mật khẩu → `ENTER`. Pattern dùng swipe theo lưới 3×3 tính từ cây UI. Vẫn dùng cơ chế "tắt tự mở khóa theo từng thiết bị khi nhập sai" của `ictl-unlock`.
- Emulator không đặt mã thì chỉ cần `WAKEUP` + vuốt.

### 5.9 App

- `app` nhận package id (`com.foo.bar`) hoặc tên hiển thị. Tên hiển thị tra qua agent (PackageManager label). Đường Shell chỉ nhận package id.
- Launch: `am start` theo launcher activity (`cmd package resolve-activity --brief`). Chờ app lên foreground tối đa 8 giây, giữ nguyên các thông điệp `Foreground`/`Blocked`/`Slow` như iOS.
- `terminate_app` dùng `am force-stop`. `open_url` dùng `am start -a android.intent.action.VIEW -d <url>`.
- `install_app` nhận `.apk` (`pm install -r`; dạng split hoặc `.apks` để builder quyết). `uninstall_app` dùng `pm uninstall`.
- Một số OEM, ví dụ MIUI "Install via USB", hiện hộp thoại xác nhận trên máy. Khi đó báo agent giống trường hợp hộp thoại hệ thống chắn màn hình.

### 5.10 Hộp thoại hệ thống (`alert_check`)

Phát hiện hộp thoại khi package foreground hoặc cửa sổ trên cùng là một trong các nguồn sau:
- `com.android.permissioncontroller` hoặc `com.google.android.permissioncontroller`
- `android` (ANR, "App isn't responding")
- dialog của SystemUI
- dialog cài đặt của OEM (danh sách cấu hình được)

Khi có, trả chữ của hộp thoại và lời nhắc chạm vào nút, giống `alert_msg` bên iOS. Hộp thoại do chính app mở thì `ictl-behavior` báo qua `alert_note(&tree)`, giống iOS.

### 5.11 Nút

`press_button` nhận thêm giá trị `back` và `recents`. Đây là mở rộng tương thích ngược theo D10.
- iOS nhận `back`/`recents` thì trả lỗi rõ ràng: "nút này chỉ có trên Android".
- Android ánh xạ: `home` → `KEYCODE_HOME`, `back` → `KEYCODE_BACK`, `recents` → `KEYCODE_APP_SWITCH`, `lock` → `KEYCODE_POWER` (chỉ khi màn hình đang sáng), `volume_up`/`volume_down` → keycode tương ứng.
- Sau `home` thì chờ launcher lên foreground, giống `HOME_SETTLE` bên iOS.

### 5.12 Vòng đời, phục hồi, Wi-Fi

Trạng thái thiết bị dùng lại `DeviceState` (đổi tên hoặc tách nếu cần). Các trạng thái riêng của Android:
- `unauthorized`: chưa chấp nhận khóa RSA. Báo người dùng bấm "Allow" trên máy.
- `offline`
- `no permissions` (udev trên Linux)
- `AgentStarting` / `AgentDown`

Supervise agent:
- Theo dõi tiến trình instrumentation và gọi `/status` định kỳ.
- Agent chết (OEM diệt, máy khởi động lại, mất adb) thì khởi động lại có backoff. Trong lúc đó chạy bằng Shell, và báo những tool tạm không dùng được (giống `NEEDS_WDA`).
- Cài hoặc cập nhật APK agent khi phiên bản trên máy khác với phiên bản được bundle.

Theo dõi `host:track-devices` để phát hiện cắm/rút. Mất kết nối thì có thời gian chờ giống iOS (`OFFLINE_ALERT_MIN`).

Wi-Fi:
- `wifi on` = bật `adb tcpip` qua USB rồi `adb connect`, hoặc dùng wireless debugging đã pair (Android 11+, có TLS).
- Handoff USB ↔ Wi-Fi theo device id (mục 5.3).
- Spike phải trả lời: instrumentation có sống qua handoff không. Nếu không, sau handoff phải khởi động lại agent, và chấp nhận vài giây gián đoạn.

`doctor` có nhóm kiểm tra riêng cho Android:
- `adb` đã cài và adb server đang chạy
- thiết bị đã authorized
- Samsung (đã kiểm chứng):
  - **Auto Blocker** đang bật. Nó chặn lệnh qua USB và chặn cài APK agent, nên `doctor` hướng dẫn tắt.
  - Agent nằm trong danh sách "Sleeping apps" / "Deep sleeping apps", hoặc chưa được loại khỏi tối ưu pin. `doctor` hướng dẫn thêm agent vào "Never sleeping apps".
- USB debugging (Security settings) trên MIUI/HyperOS (chưa test)
- agent đã cài, đúng phiên bản, đang chạy
- "Stay awake", và tùy chọn "Disable adb authorization timeout"
- emulator nhận ra được tên AVD

### 5.13 Viewer (giai đoạn sau)

- Bản đầu: viewer dùng ảnh chụp, tức đường `Screenshot` đang có.
- Giai đoạn sau: `scrcpy-server` (Apache-2.0) cho luồng H.264, đưa vào `ictl-video`. Thông điệp `0` đã có trường `codec` cho WebCodecs. Thêm `Request::ScreenStream` dạng chung có trường codec, hoặc một request mới; builder quyết sao cho client cũ không vỡ.

### 5.14 Bề mặt MCP

- Tên tool, tham số và định dạng trả về không đổi.
- `iphone_status` có thêm dòng nền tảng và phiên bản Android. `iphone_list_devices` có thêm `platform`, và với emulator là `emulator`.
- Hướng dẫn của server (`schema.rs:14`) hiện viết cứng "Controls a real iPhone…". Khi `initialize`, MCP hỏi daemon nền tảng (qua `Status` hoặc `Daemon`), rồi chọn bộ hướng dẫn và mô tả tool tương ứng: iOS giữ nguyên chữ hiện tại; Android nói về Android, nút `back`, package id. Không hỏi được daemon thì dùng bản iOS như hiện nay.
- Dev tools (`web_targets`/`web_eval`): Chrome và WebView qua socket `localabstract:chrome_devtools_remote` / `webview_devtools_remote_<pid>`. Chỉ WebView có bật debug mới dùng được. Không bắt buộc ở các giai đoạn đầu.

### 5.15 Phân phối và license

- Phụ thuộc hệ thống `adb`: `.deb` thêm `Recommends: adb` (hoặc `android-tools-adb`), Homebrew dùng `android-platform-tools`. Installer và `setup` kiểm tra `adb`. Không bundle `adb`.
- **Chỉ là fork cá nhân** (`antran-qe/iphone-control`), không đưa lên upstream. Vì vậy chọn cách nhanh nhất cho APK agent:
  - Tải APK server và test từ release chính thức của `appium-uiautomator2-server`.
  - Khóa phiên bản và SHA-256 trong repo.
  - Ký lại bằng một keystore cá nhân. Keystore nằm ngoài repo, được nạp vào CI qua GitHub Actions secret.
  - Dùng cùng một key qua mọi bản release, để APK cập nhật đè lên được trên máy.
  - Ghi vào `THIRD_PARTY.md` và `docs/licensing.md` (Apache-2.0).
- Không cần build APK từ source, không cần Android SDK hay Gradle trong `release.yml`, ngoài `apksigner` (từ build-tools) để ký lại.
- Client adb: lựa chọn của người viết là tự viết một client tối thiểu cho giao thức adb server (`host:*`, `shell,v2`, `exec`, `sync` để đẩy APK). Giao thức nhỏ và ổn định, và tránh thêm dependency. Builder có thể chọn crate `adb_client` nếu thấy hợp hơn, nhưng phải khóa phiên bản theo D9.

### 5.16 Hồ sơ OEM

Yêu cầu: phủ các dòng máy Android phổ biến, không chỉ Android gốc. Khác biệt theo hãng phải gom về một chỗ, không rải `if samsung` khắp daemon.

- **Nhận diện hãng** khi gắn thiết bị, qua `getprop`:
  - `ro.product.manufacturer`
  - `ro.build.version.oneui` (Samsung)
  - `ro.miui.ui.version.name` / `ro.mi.os.version.name` (Xiaomi MIUI/HyperOS)
  - `ro.build.version.opporom` (Oppo/Realme/OnePlus ColorOS)
  - `ro.vivo.os.version` (Vivo)

  Kết quả là một `OemProfile`, ghi vào `DeviceInfo` và hiện trong `iphone_status`.
- **Nội dung của `OemProfile`** là dữ liệu, không phải code rẽ nhánh:
  - package của hộp thoại quyền và hộp thoại hệ thống, cho `alert_check`. Ví dụ Xiaomi dùng `com.lbe.security.miui`, Oppo/Realme dùng `com.coloros.securitypermission`.
  - hộp thoại xác nhận khi cài app qua USB
  - package launcher, cho `home` và chờ màn hình chính
  - package keyguard và cách đọc trạng thái khóa
  - các bước kiểm tra và lời hướng dẫn cho `doctor`
  - các cài đặt pin cần tắt cho agent
- **Bảng các profile** nằm trong một file dữ liệu của `ictl-android`, có unit test. Thêm hãng hoặc phiên bản mới thì sửa dữ liệu và thêm fixture, không đụng logic.
- **Profile `generic`** (Android gốc) là mặc định. Một hãng chưa có profile vẫn chạy được bằng `generic`, và `iphone_status` ghi rõ "chưa kiểm chứng trên hãng này".
- **Fixtures** gồm cây UI và output `dumpsys` cho từng hãng, lưu tại `crates/ictl-ui/tests/fixtures/android/<oem>/`.

### 5.17 Bảo mật

- adb server chỉ lắng nghe localhost, mô hình tin cậy giống usbmuxd. Ghi rõ điều này trong `SECURITY.md`.
- Không dùng `adb tcpip` lâu dài trên mạng không tin cậy. Ưu tiên wireless debugging có pairing (TLS). Khi bật `tcpip`, nhắc người dùng.
- Mã mở khóa lưu theo device id, giống iOS. Không bao giờ dùng chung mã giữa hai thiết bị.

## 6. Mức tương thích từng tool

| Tool | Agent | Shell | Ghi chú |
|---|---|---|---|
| `status`, `list_devices`, `select_device` | Đủ | Đủ | Danh tính theo mục 5.3 |
| `screenshot` | Đủ | Đủ | Màn hình FLAG_SECURE ra đen; trả về thông điệp giải thích |
| `list_elements`, `tap_element`, `wait_for`, `scroll_collect` | Đủ | Không | Shell trả lỗi "tạm không dùng được" |
| `tap`, `long_press`, `swipe` | Đủ | Đủ | |
| `type_text` | Đủ (Unicode qua `setText`) | Chỉ ASCII, không đọc lại | Mục 5.7 |
| `press_button` | Đủ + `back`/`recents` | Đủ | |
| `list_apps`, `launch_app`, `terminate_app`, `open_url` | Đủ | Chỉ package id | |
| `install_app`, `uninstall_app` | Đủ | Đủ | APK |
| `app_logs`, `crash_reports` | `logcat`; crash qua `-b crash` | Như cột Agent | ANR và tombstone cần root, emulator thì có |
| `batch`, `confirm`, `nope` | Đủ | Đủ | Chạy ở MCP hoặc tasks, không phụ thuộc nền tảng |
| `then=elements`/`then=screenshot` | Đủ | Chỉ `screenshot` | |
| `web_targets`, `web_eval` | Một phần | Một phần | Dev tools, ngoài cam kết D10 |

## 7. Kiểm thử và tiêu chí parity

- **Unit test:** ánh xạ uiautomator sang `Node`, chuẩn hóa `kind`, quy đổi dp, mã hóa tên file lease, gộp endpoint theo device id, `AndroidRoute` cho từng tool. `ictl-behavior` test bằng `Surface` giả.
- **CI** chạy trên fork public `antran-qe/iphone-control`, dùng runner Linux tiêu chuẩn của GitHub, có KVM. Job emulator nặng nên chỉ chạy khi có thay đổi ở đường dẫn liên quan, và có cache AVD. Job Linux có KVM chạy emulator (API 34, image x86_64 có Google APIs) và `tests/device/scenarios.py --platform android` qua MCP. Mỗi PR có đụng `ictl-android*`, `ictl-behavior`, `ictl-runtime` hoặc `ictl-ui` đều phải qua.
- **Máy thật:** `run.py` và `scenarios.py` với bộ kỳ vọng theo nền tảng (nhãn tab, app mẫu). Bổ sung các bước dùng app mẫu có sẵn trên Android, hoặc một APK test nhỏ do dự án bundle; builder quyết.
- **Task control:** daemon Android tự viết phần chặn theo task (mục 5.2), nên `tests/device/tasks.py` phải chạy được trên cả hai nền tảng: pause, takeover, confirm, chặn input không có token, giới hạn thao tác theo thiết bị. Đây là cách chặn lệch ngữ nghĩa an toàn giữa hai bản.
- **Không hồi quy iOS:** mọi PR tách `ictl-runtime` phải chạy đủ Required tests trên iPhone, kể cả `compare.py`.
- Regression case cho Android ghi vào `docs/dev/regression-cases.md` với nhãn nền tảng.

**Tiêu chí "cùng hành vi" để đóng dự án:**
- Mọi scenario áp dụng được cho Android đều PASS trên emulator trong CI.
- Mọi scenario đó cũng PASS trên máy thật theo ma trận dưới đây, qua USB và qua Wi-Fi. Một hãng chỉ được ghi là "hỗ trợ" khi đã PASS trên ít nhất một máy thật của hãng đó.

| Mức | Hãng / skin | Dòng máy đại diện | Máy |
|---|---|---|---|
| 1 (bắt buộc để đóng dự án) | Google, Android gốc | Pixel | Pixel 5 của người dùng |
| 1 | Samsung One UI (ưu tiên 6+) | Galaxy A, Galaxy S | máy Samsung của team |
| 2 (dự án tiếp theo, làm khi có máy; không chặn việc đóng bản này) | Xiaomi MIUI/HyperOS | Redmi Note, Xiaomi | chưa có, xem mục 9 |
| 2 | Oppo / Realme / OnePlus (ColorOS) | Oppo A/Reno, Realme | chưa có |
| 2 | Vivo FuntouchOS / OriginOS | Vivo Y/V | chưa có |

- Phạm vi phiên bản Android còn lại được phủ bằng emulator. CI chạy API 34 cho mỗi PR, và API 30 (Android 11, bản thấp nhất hỗ trợ) chạy theo lịch hằng ngày hoặc khi chạy tay. Emulator API 35 chạy cục bộ trước mỗi release.
- Cho tới khi hãng mức 2 nào PASS trên máy thật, profile của hãng đó viết theo tài liệu công khai, và `doctor` cùng `iphone_status` ghi rõ "chưa kiểm chứng".

## 8. Giai đoạn

| Giai đoạn | Nội dung | Điều kiện xong |
|---|---|---|
| 0. Spike (máy thật + emulator) | Đo độ trễ của agent và shell. Kiểm tra instrumentation có sống qua handoff USB→Wi-Fi không, và có sống khi rút cáp với agent chạy qua Wi-Fi không. Đọc `ro.serialno`/tên AVD. Thử trên Pixel 5, một máy Samsung của team, và emulator API 30/34. | Báo cáo theo các ngưỡng bên dưới. **Dừng để người dùng duyệt** trước giai đoạn 1. |
| 1. Hợp đồng chung | `ictl-types` mở rộng, `ictl-runtime` (nhỏ) tách ra, `ictl-ui` có `Profile`, registry lọc theo nền tảng | iOS qua đủ Required tests, `compare.py` không chậm hơn |
| 2. `ictl-behavior` + `ictl-android` | Tầng quyết định (iOS chuyển sang dùng), tầng điều phối, trait `Surface`, client adb, client agent, cây UI, tọa độ | Unit test và fixtures; iOS qua Required tests và `compare.py` |
| 3. Daemon Android (emulator) | Vòng đời, dispatch, 18 tool, job CI emulator | Scenario PASS trên emulator |
| 4. Máy thật | Unlock, `doctor` theo OEM, Wi-Fi, supervise agent, thông báo | Tiêu chí parity ở mục 7 |
| Tiếp theo (ngoài bản này) | Phủ dòng phổ biến mức 2: hoàn thiện `OemProfile` và fixtures cho Xiaomi, Oppo/Realme, Vivo trên máy thật | Mỗi hãng mức 2 PASS scenario trên ít nhất một máy. Bắt đầu khi có máy |
| 5. Viewer video | scrcpy H.264 | Viewer xem trực tiếp, ít nhất 30 fps |

**Ngưỡng quyết định cho spike** (lựa chọn của người viết; đo median trên emulator API 34 và Pixel 5):

| Chỉ số | Ngưỡng |
|---|---|
| `tap` + `then=elements` | ≤ 1.5 s (emulator), ≤ 2.0 s (máy thật) |
| `screenshot` | ≤ 0.8 s |
| `list_elements` trên màn hình thường | ≤ 1.0 s |
| Đọc cây trên màn hình có animation liên tục (video, loader) | **Bắt buộc**: đọc được, không lỗi idle |
| Handoff USB → Wi-Fi | **Bắt buộc**: agent sống sót, hoặc tự khởi động lại trong ≤ 10 s mà không gửi lại input |
| Pixel 5 và Samsung, màn hình tắt để không (Samsung: sau khi đã làm theo `doctor`) | Agent còn sống sau 60 phút, hoặc tự khởi động lại khi có thao tác tiếp theo |

- UiAutomator2 trượt một ngưỡng **bắt buộc**, và không cấu hình được để qua: chuyển sang tự viết agent (AccessibilityService + instrumentation). Kéo theo build Kotlin/Gradle trong CI và một protocol riêng; giai đoạn 2–4 lập kế hoạch lại sau điểm dừng.
- Chỉ trượt ngưỡng độ trễ: giữ UiAutomator2 và tối ưu ở giai đoạn 3.
- Ngưỡng độ trễ của Android được đưa vào `compare.py`, làm mốc để chặn hồi quy về sau.

## 9. Rủi ro còn mở

1. Instrumentation chết khi phiên adb shell bị cắt (handoff, rút cáp). Spike trả lời.
2. OEM diệt agent hoặc chặn input. Giảm bằng `OemProfile` + `doctor` + supervise. Pixel và Samsung kiểm chứng trên máy của người dùng và team. **Chưa có nguồn máy cho các hãng mức 2** (Xiaomi, Oppo/Realme, Vivo): cần mượn máy thật, hoặc thuê dịch vụ device lab cho phép `adb` từ xa. Đã chốt: bản này đóng ở mức 1 (Pixel + Samsung). Mức 2 là dự án tiếp theo, bắt đầu khi có máy. Kiến trúc `OemProfile` vẫn làm ngay trong bản này, để mức 2 chỉ cần thêm dữ liệu và fixtures.
3. Cây UI của app Compose hoặc game nghèo thông tin. Agent dùng ảnh chụp, giống game trên iOS.
4. `setText` làm khác hành vi gõ phím: không chạy autocorrect, một số app không nhận vì chỉ lắng nghe sự kiện phím. Fallback ở mục 5.7 và có regression case riêng.

## 10. Để builder quyết

- Tên cụ thể của crate, module và kiểu dữ liệu. Đường biên chính xác của trait `Surface`.
- Đổi tên hay tách `DeviceState` cho Android.
- Hỗ trợ split APK hoặc `.apks`.
- Có giữ một phiên `adb shell` dài hay mở phiên theo từng lệnh, tùy kết quả đo ở spike.
- APK test do dự án bundle cho scenario máy thật.
- Cách mở rộng `ScreenStream` cho viewer (giai đoạn 5).
