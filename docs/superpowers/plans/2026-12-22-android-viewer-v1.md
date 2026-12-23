# Android viewer — bản 1 (hình sống qua MJPEG của UiAutomator2) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Mở control page (`iphone-control viewer`, hoặc viewer service của một instance Android) với một máy Android thì thấy hình sống khoảng 10 khung/giây. Bấm, giữ và vuốt trên hình thì điều khiển được máy. Các lệnh MCP không chậm đi vì có người đang xem.

**Architecture:**
- **Nguồn hình.** Agent UiAutomator2 v10.6.6 có sẵn một MJPEG server ở cổng 7810 trên máy. Daemon Android trả `Request::MjpegStream` bằng cách mở cổng đó qua adb và chuyển tiếp nguyên byte, đúng như daemon iOS chuyển tiếp MJPEG của WDA (`crates/ictl-daemon/src/mjpeg.rs`).
  - Luồng không giữ khóa thiết bị.
  - Luồng kết thúc khi đổi thiết bị hoặc agent dừng.
- **Kích thước màn hình.** Daemon Android công bố `DaemonSnapshot.display` lấy từ geometry của agent. Thiếu trường này, trang chỉ "xem" và mọi thao tác chạm bị từ chối.
- **Viewer** biết thiết bị là Android nhờ `DaemonSnapshot::platform()`:
  - không bao giờ bật live touch hay video của máy (đường iOS 27);
  - không in chữ iOS lúc khởi động;
  - nhãn nguồn hình là UiAutomator2.

  Thao tác chạm đi đường Tap/LongPress/Swipe sẵn có. Đường `/video` (H.264 dựng lại từ MJPEG trên máy tính) giữ như với iPhone iOS 17–26.
- **Bước đầu tiên** là đo xem lệnh chụp màn hình MCP tốn thời gian ở đâu (D31). Chỉ đo, không sửa.

**Tech Stack:** Rust (workspace hiện có, không thêm dependency), JS của trang (`crates/ictl-viewer/web`), Node test (`tests/viewer`), Python stdlib (`tests/device`).

**Spec:** `docs/superpowers/specs/2026-12-19-android-support-design.md` mục 5.13.
- Người dùng chốt ngày 2026-12-22: bản 1 chuyển tiếp MJPEG của UiAutomator2 (hướng A), không chụp màn hình liên tục. scrcpy H.264 để sau.
- Task 6 sửa câu "Bản đầu: viewer dùng ảnh chụp" trong spec cho khớp.
- Nghiên cứu (chỉ tham khảo, plan này mới ràng buộc):
  - `/private/tmp/claude-502/s/186127852986/scratchpad/viewer-recon.md`
  - `/private/tmp/claude-502/s/186127852986/scratchpad/viewer-measure.md`

**Đã đo (máy giả lập API 36, agent đang chạy với daemon):**
- `GET /` vào cổng 7810 trả `HTTP/1.0 200 OK`, `Content-Type: multipart/x-mixed-replace; boundary=--BoundaryString`.
- Mỗi phần là `--BoundaryString\r\nContent-type: image/jpg\r\nContent-Length: N\r\n\r\n<jpeg>\r\n\r\n`.
- 57 khung trong 6 s. Khung đầu tới sau 0,38 s. Mỗi khung khoảng 26 KB. Màn hình đứng yên thì khung cũ vẫn được gửi lại.
- Agent còn sót sau khi daemon chết (UiAutomation mất) thì cổng vẫn mở nhưng không ra khung nào. Logcat báo `Could not take screenshot: UiAutomation returned null`.
- `adb exec-out screencap` chậm hơn đường chụp của UiAutomator2: Pixel 1,5–2,6 s, máy giả lập 0,8–1,7 s. Không phải lối tắt.

**Branch:** `feat/android-viewer`, tách từ `main` `06ca87e`. Worktree `../iphone-control-android-viewer`.

**Phạm vi.**
- **Không làm:**
  - scrcpy / H.264 từ máy (plan sau);
  - `Request::ScreenStream` và `Request::Touch` cho Android (vẫn trả "Not available on Android");
  - đổi mọi chữ iOS/WDA khác trên trang (chỉ đổi nhãn nguồn hình và chữ lúc khởi động);
  - làm nhanh lệnh chụp màn hình MCP (Task 1 chỉ đo; sửa là plan sau).
- **Issue riêng:** ẩn chữ đã gõ trong task log (cả hai nền tảng).

## Thay đổi khi thực hiện

Plan viết trước khi làm. Khi làm, những điều dưới đây khác với thân các task bên dưới (thân task giữ nguyên; đọc phần này trước):

- **(a) `publish_display` bị bỏ.** `publish` là nơi duy nhất ghi `display` (Task 2 vẫn nhắc `publish_display` và ba chỗ gọi nó).
- **(b) `mjpeg_route` do `publish` tính từ `Inner`**, gửi bằng `send_if_modified` nên chỉ báo khi đổi, và mang theo id instance của agent (`MjpegRoute.agent`). Không đặt route trong `supervise` và không xóa ở mỗi chỗ `running = None` như Task 3 viết.
- **(c) Không dùng `Tasks::admit` cho luồng hình.** Request mang token task bị từ chối: "An AI task can't open the picture stream". Android không có cổng admission; luồng kết thúc nhờ route watch khi đổi thiết bị, đổi kết nối hoặc agent khởi động lại.
- **(d) `/video?src=device` trả 404 trên Android dù phiên bản nào**, và `hid` là `false` trên Android.
- **(e) Chạy cục bộ dùng một daemon riêng gắn cố định vào emulator**, vì `tests/device/android_ci.sh` từ chối khi có hai thiết bị adb (emulator và Pixel cùng cắm).
- **(f) Android xoay ngang.** Daemon Android công bố kích thước theo hướng hiện tại (r90 → 914×411 dp), khác iOS (kích thước dọc + `rotation`). Trang dùng đúng kích thước đã công bố và không xoay hình của Android (`dims()` và `wdaTurn` kiểm `S.platform`); đường iOS không đổi. Test: `tests/viewer/landscape.test.mjs`.

## Global Constraints

- **Đường dẫn iOS không đổi** (spec 5.0): `crates/ictl-daemon`, `crates/ictl-device`, `crates/ictl-wda`, `crates/ictl-ax`, `crates/ictl-sign`, `crates/ictl-unlock`, `crates/ictl-webinspector`, `crates/ictl-video`. Mỗi task kết thúc bằng `git diff --quiet main -- <các đường dẫn đó>` (exit 0).
- **Crate dùng chung: chỉ thêm.**
  - Plan này đụng `ictl-android`, `ictl-android-daemon`, `ictl-viewer` (Rust và `web/`), cùng tài liệu và `tests/`.
  - Không đụng `ictl-protocol`, `ictl-types`, `ictl-tasks`, `ictl-behavior`, `ictl-mcp`, `ictl-update`, `apps/iphone-control`.
  - Không thêm biến thể vào `Request`/`Response` và không thêm trường vào `DaemonSnapshot`. Mọi thứ cần đều đã có: `MjpegStream`, `display`, `instance.registry` → `platform()`.
- **iOS trên viewer không đổi.**
  - Với một daemon iOS, `/api/info` ra đúng từng giá trị như trước.
  - Chữ khởi động của viewer giữ nguyên từng byte.
  - Trang hiện đúng như trước.
  - Test phải khóa những điều này lại.
- **Luồng MJPEG không giữ khóa thiết bị** (`docs/architecture.md:72`, regression #183). Lệnh MCP chạy song song với luồng không phải chờ luồng.
- **Chuỗi trả về.**
  - Viết song ngữ bằng `ictl_l10n::tr!`/`trf!`, tiếng Trung trước, tiếng Anh sau. Bản tiếng Anh không có ký tự CJK.
  - Lỗi trùng với iOS thì dùng đúng câu của iOS: "Phone not connected", "The controlled device or connection changed".
- **Lệnh bắt buộc trước mỗi commit Rust:**
  - `cargo fmt -p ictl-android -p ictl-android-daemon -p ictl-viewer -p iphone-control -- --check`
  - `cargo clippy --workspace --all-targets --all-features --locked -- -D warnings`
  - `cargo clippy --workspace --all-targets --locked -- -D warnings`
  - `cargo test --workspace --all-features --locked`
  - `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --all-features --locked --document-private-items`
  - `python3 tests/check_regression_cases.py && python3 -m unittest discover -s tests/device -p 'test_*.py'`
  - Đụng `ictl-viewer`: `node --test tests/viewer/*.test.mjs` và `node tests/viewer/smoke.mjs --binary target/debug/iphone-control` (`CONTRIBUTING.md:32-34`).
  - `git diff --quiet main -- <đường dẫn iOS>`
- **Thiết bị:**
  - Test trên thiết bị chạy trên máy giả lập cục bộ. Pixel chỉ ở Task 7 khi người dùng cho phép.
  - Không `locksettings`. Không đổi mã khóa, tài khoản, Wi-Fi, tùy chọn nhà phát triển. Không gõ vào màn hình lạ. Không reboot máy giả lập (nó có PIN).
  - Không chạy scenario `lock` trên máy giả lập cục bộ.
- **Dữ liệu riêng tư:**
  - Fixture, tài liệu và log dán vào PR không có serial thật, tên AVD (trừ `ictl-ci`), tên Wi-Fi, tên tài khoản, IP LAN.
  - Placeholder là `0A1B2C3D4E5F`, `192.0.2.10`, `emulator:ictl-ci`.
- **Commit:** bằng git identity của người dùng, message dạng `type(scope): mô tả`. Không có `Co-Authored-By` hay dòng ghi AI.

## Review Focus

1. **Agent mất UiAutomation:** cổng 7810 mở mà không ra khung nào. Kỳ vọng: luồng tự kết thúc sau `MJPEG_IDLE` (8 s) không có byte nào, có log cảnh báo, viewer tự nối lại; không treo mãi. → Test `a_stalled_picture_ends_the_stream` ở Task 3.
2. **Có người xem trong lúc MCP chạy một lệnh dài.** Kỳ vọng: hình vẫn chạy, lệnh MCP không chờ luồng, vì luồng không giữ khóa thiết bị. → Test `a_stream_holds_no_device_lock` ở Task 3.
3. **Đổi thiết bị, agent khởi động lại hoặc dừng giữa chừng.** Kỳ vọng: luồng cũ kết thúc với "The controlled device or connection changed", không bao giờ phát hình của máy khác. → Test `the_stream_ends_when_the_route_changes` ở Task 3.
4. **Xoay màn hình khi đang xem.** Kỳ vọng: `display` được công bố lại (id có góc xoay mới) ngay sau lần đọc màn hình kế tiếp; chạm theo id cũ bị từ chối "Display changed" thay vì chạm sai chỗ. → Test `a_rotation_read_republishes_the_display` ở Task 2.
5. **Viewer với iPhone không đổi.** Kỳ vọng: `/api/info` và chữ khởi động như trước, kể cả với iPhone iOS 27 (live touch, device video). Chỉ daemon Android mới tắt chúng. → Test `ios_info_is_unchanged` và `android_never_gets_live_touch_or_device_video` ở Task 5.

---

### Task 1: Đo xem lệnh chụp màn hình Android tốn thời gian ở đâu

**Files:**
- Modify: `crates/ictl-android-daemon/src/tools/mod.rs` (`screenshot`, ~150-186)
- Create: `docs/dev/android-screenshot-timing.md`

**Interfaces:**
- Consumes: không có.
- Produces: tài liệu số đo, dùng ở D32 (Task 6). Không có API mới.

- [ ] **Step 1: Thêm log thời gian theo từng chặng** trong `screenshot`, ở mức `tracing::debug!` với target `ictl_android_daemon::timing`. Một dòng cho mỗi lần chụp, các trường tính bằng ms:
  - `unlock_check` (`ensure_unlocked_for_look`)
  - `display` (`dev.screen()`)
  - `agent` (`screenshot_png`: HTTP của UiAutomator2 cộng base64)
  - `decode` (`decode_with_thumb`)
  - `encode` (resize và JPEG)
  - `total`

  Không đổi hành vi, không đổi câu trả lời.
- [ ] **Step 2: Đo trên máy giả lập.**
  - Bật daemon ghim vào máy giả lập, theo cách của `tests/device/android_ci.sh`, với `RUST_LOG=ictl_android_daemon::timing=debug`.
  - Gọi `iphone_screenshot` 10 lần qua `mcp --local`.
  - Ghi trung vị từng chặng vào `docs/dev/android-screenshot-timing.md`, gồm: máy, API, bản debug hay release, số lần đo.
  - Thêm một đoạn "chỗ có thể nhanh hơn" chỉ nêu điều số đo cho thấy, chưa làm gì.
- [ ] **Step 3: Chạy các lệnh bắt buộc.** Kỳ vọng: PASS, đường dẫn iOS rỗng.
- [ ] **Step 4: Commit** `perf(android-daemon): log where a screenshot's time goes`

### Task 2: Daemon Android công bố kích thước màn hình

**Files:**
- Modify: `crates/ictl-android-daemon/src/core.rs` (`publish` ~437-464), `crates/ictl-android-daemon/src/dispatch.rs` (cuối `handle_admitted` ~147-198), `crates/ictl-android-daemon/src/supervise.rs` (chỗ agent sẵn sàng ~351-366 và chỗ `running = None` ~294-312)
- Test: `crates/ictl-android-daemon/src/core/tests.rs` hoặc `src/dispatch/tests.rs` (theo chỗ có rig phù hợp)

**Interfaces:**
- Consumes: `AndroidSurface::geometry() -> DisplayGeometry` (`ictl-android/src/surface.rs:438`, id dạng `"{px_w}x{px_h}@{density}r{rotation}"`); `Dev` chuyển tiếp nó.
- Produces:
  - `DaemonSnapshot.display = Some(geometry)` khi có agent đang chạy trên thiết bị đang điều khiển, `None` khi không có.
  - `Daemon::publish_display(&self, g: &Inner)`. Hàm này dùng `send_if_modified` nên chỉ gửi khi geometry đổi.
  - Hàm được gọi ở ba chỗ: lúc agent sẵn sàng, lúc agent dừng hoặc mất, và sau mỗi request thiết bị đã xử lý xong (`handle_admitted`).

- [ ] **Step 1: Viết test hỏng.**
  - `the_display_is_published_once_the_agent_is_ready`: rig có agent với geometry `1080x2400@420r0`. Snapshot có `display.id == "1080x2400@420r0"`, `width`/`height` bằng dp (411.43 × 914.29, sai số 0.01), `rotation == 0`.
  - `no_agent_no_display`: không có agent thì `display` là `None`.
  - `a_rotation_read_republishes_the_display`: sau một request đọc màn hình mà geometry đổi sang `r90`, snapshot có id mới. Không đổi thì `display` không được gửi lại: số lần snapshot đổi giữ nguyên.
- [ ] **Step 2: Chạy `cargo test -p ictl-android-daemon`.** Kỳ vọng: FAIL.
- [ ] **Step 3: Cài đặt `publish_display`** và gọi ở ba chỗ nêu trên. `publish` cũng đặt `display`, để một lần publish đầy đủ không xóa mất nó.
- [ ] **Step 4: Chạy test.** Kỳ vọng: PASS. Chạy các lệnh bắt buộc.
- [ ] **Step 5: Commit** `feat(android-daemon): the snapshot carries the screen's geometry`

### Task 3: Daemon Android trả `MjpegStream` bằng MJPEG của UiAutomator2

**Files:**
- Modify: `crates/ictl-android/src/u2.rs` (thêm hằng số và hàm mở cổng), `crates/ictl-android-daemon/src/core.rs` (trường `mjpeg_route`), `crates/ictl-android-daemon/src/supervise.rs` (đặt/xóa route), `crates/ictl-android-daemon/src/server.rs` (~371-380, nhánh stream), `crates/ictl-android-daemon/src/dispatch/check.rs` (bỏ `MjpegStream` khỏi `not_on_android`, sửa doc)
- Create: `crates/ictl-android-daemon/src/mjpeg.rs`
- Test: `crates/ictl-android-daemon/src/mjpeg.rs` (mod tests), `crates/ictl-android/src/adb/tests.rs`, `crates/ictl-android-daemon/src/dispatch/tests.rs` (`ios_only_request_says_not_on_android`), `crates/ictl-android-daemon/tests/server.rs`

**Interfaces:**
- Consumes: `Adb::open(&AdbTarget, service) -> AdbStream` (`ictl-android/src/adb/mod.rs:165`); `Daemon.tasks` (admission); `Daemon::controlled_changes_from` hoặc tương đương của daemon Android, nếu có.
- Produces:
  - `ictl_android::u2::MJPEG_SERVICE: &str = "tcp:7810"`.
  - `pub async fn open_mjpeg(adb: &Adb, target: &AdbTarget) -> Result<AdbStream, AdbError>`: mở `tcp:7810`, ghi `GET / HTTP/1.1\r\nHost: localhost\r\n\r\n` rồi flush.
  - `pub(crate) struct MjpegRoute { pub udid: String, pub target: AdbTarget }`.
  - `Daemon.mjpeg_route: watch::Sender<Option<MjpegRoute>>`:
    - đặt khi agent sẵn sàng (cạnh `tracing::info!("The UiAutomator2 agent is ready")`);
    - xóa (`None`) ở mọi chỗ `agent.running = None` và khi thiết bị điều khiển đổi.
  - `pub(crate) async fn stream(d: &Daemon, reader, w, expect_udid: Option<String>, task: Option<String>)` trong `mjpeg.rs`. Hằng số:
    - `OPEN_TIMEOUT = 8 s`
    - `MJPEG_IDLE = 8 s` (bằng `STREAM_IDLE` của viewer)
    - `RELAY_BUF_BYTES = 256 KiB`

- [ ] **Step 1: Viết test hỏng.**
  - `ictl-android`, `open_mjpeg_sends_one_get_to_port_7810`: server adb giả nhận đúng service `tcp:7810` và đúng dòng `GET / HTTP/1.1\r\nHost: localhost\r\n\r\n`.
  - `mjpeg.rs`, dùng `tokio::io::duplex` cho phía máy và phía client, theo khuôn test của `crates/ictl-daemon/src/mjpeg.rs`:
    - `the_agents_picture_is_relayed_unchanged`: phía máy gửi đúng khuôn đã đo (đầu `HTTP/1.0 200 OK`, hai phần `--BoundaryString`, mỗi phần có `Content-Length` và `\r\n\r\n` sau JPEG). Client nhận dòng `{"kind":"text","text":"streaming"}` rồi đúng từng byte đó. Không thêm dependency `ictl-video` vào daemon Android: việc viewer đọc được khuôn này do Task 4 kiểm tra.
    - `no_ready_agent_is_refused`: route `None` thì trả lỗi "The UiAutomator2 agent is not ready" / "UiAutomator2 代理还未就绪" và không mở gì.
    - `another_device_is_refused`: `expect_udid` khác thiết bị đang điều khiển thì trả "The controlled device or connection changed".
    - `the_stream_ends_when_the_route_changes`: đặt route mới giữa chừng thì relay dừng và client thấy EOF.
    - `a_stalled_picture_ends_the_stream` (`start_paused`): phía máy im lặng thì relay dừng sau `MJPEG_IDLE` và có một dòng `tracing::warn!`.
    - `the_stream_ends_when_the_client_goes_away`: client đóng thì phía máy bị đóng.
  - `tests/server.rs`, `a_stream_holds_no_device_lock`: mở `mjpeg_stream` với fake device có route; trong lúc luồng chạy, một `Request::Status` vẫn trả lời bình thường, không "busy" và không phải chờ.
  - `dispatch/tests.rs`: `ios_only_request_says_not_on_android` bỏ `MjpegStream`. `ScreenStream` và `Touch` vẫn bị từ chối như cũ.
- [ ] **Step 2: Chạy `cargo test -p ictl-android -p ictl-android-daemon`.** Kỳ vọng: FAIL.
- [ ] **Step 3: Cài đặt.**
  - `server.rs` xử lý `Request::MjpegStream` như `TaskOpen`/`TaskEvents`: trả lease bảo trì rồi gọi `mjpeg::stream`, không qua `handle` và không lấy khóa thiết bị. Lý do giống iOS (`ictl-daemon/src/lib.rs:425-455`): trang xem hàng giờ không được chặn update; update dừng daemon thì luồng tự kết thúc.
  - Admission: request đi qua `Tasks::admit` giống mọi request khác, nên luồng của một task bị từ chối khi task không được nhìn. Luồng kết thúc khi pass bị thu hồi, nếu `Tasks` có tín hiệu đó; nếu không có thì ghi rõ trong report.
  - Relay chạy trên `tokio::spawn` như iOS. Kết thúc khi: client EOF, route đổi, pass bị thu hồi, hoặc `MJPEG_IDLE` không có byte nào từ máy.
- [ ] **Step 4: Chạy test.** Kỳ vọng: PASS. Chạy các lệnh bắt buộc.
- [ ] **Step 5: Kiểm tra trên máy giả lập.**
  - Bật daemon ghim vào máy giả lập, theo cách của `android_ci.sh`.
  - Một script Python nhỏ (để trong scratchpad, không commit) gửi `{"op":"mjpeg_stream"}` vào socket rồi đếm khung trong 6 s. Kỳ vọng: từ 30 khung trở lên.
  - Trong lúc đó gọi `iphone_list_elements` qua `mcp --local`. Kỳ vọng: trả lời trong khoảng thời gian như khi không xem.
  - Ghi cả hai số vào report.
- [ ] **Step 6: Commit** `feat(android-daemon): the control page's picture relays the agent's MJPEG`

### Task 4: Kiểm tra viewer đọc được khuôn của UiAutomator2

**Files:**
- Test: `crates/ictl-viewer/src/tests.rs` (cạnh `mjpeg_relays_a_frame_and_ends_on_disconnect` ~1041)

**Interfaces:**
- Consumes: khuôn byte đã đo ở Task 3.
- Produces: không có code mới, trừ khi test hỏng (xem Step 2).

- [ ] **Step 1: Viết test** `uiautomator2_mjpeg_reaches_the_page`: một "điện thoại" trong bộ nhớ gửi đúng khuôn của UiAutomator2. Bao gồm `HTTP/1.0`, `Content-type: image/jpg` viết thường, và `\r\n\r\n` sau mỗi JPEG. Kiểm tra: `serve_mjpeg` ra hai phần `--ictl` với đúng hai JPEG.
- [ ] **Step 2: Chạy `cargo test -p ictl-viewer uiautomator2`.**
  - PASS: test này khóa khuôn lại, không cần code.
  - FAIL: dừng và báo controller, vì sửa parser là sửa `ictl-video` (đường dẫn iOS). Không tự sửa.
- [ ] **Step 3: Chạy các lệnh bắt buộc.**
- [ ] **Step 4: Commit** `test(viewer): the agent's MJPEG framing reaches the page`

### Task 5: Viewer biết thiết bị là Android

**Files:**
- Modify:
  - `crates/ictl-viewer/src/api.rs` (`info_from_snapshot` ~62-95)
  - `crates/ictl-viewer/src/lib.rs` (chữ khởi động ~394-401)
  - `crates/ictl-viewer/src/stream.rs:38`, `crates/ictl-viewer/src/events.rs:542` (chỗ dùng `major_version()` đọc Android 16 thành iOS 16)
  - `crates/ictl-viewer/web/js/video.js` (`renderFeed`, nhãn nguồn hình), `crates/ictl-viewer/web/js/info.js` (đọc `platform`)
- Test: `crates/ictl-viewer/src/tests.rs`, `tests/viewer/*.test.mjs`

**Interfaces:**
- Consumes: `DaemonSnapshot::platform() -> Platform` (`ictl-protocol/src/snapshot.rs:480`), `Platform::Android`/`Ios`, `Display` ra `"android"`/`"ios"`.
- Produces:
  - `/api/info` có thêm khóa `"platform": "ios" | "android"`.
  - Với Android: `live_touch = false` và `device_video = false`, bất kể phiên bản.
  - Với iOS: mọi khóa khác giữ nguyên giá trị.

- [ ] **Step 1: Viết test hỏng.**
  - `android_never_gets_live_touch_or_device_video`: snapshot có `instance.registry = /x/instances-android` và thiết bị có `product_version = "27"`. Kỳ vọng `platform == "android"`, `live_touch == false`, `device_video == false`, còn `display` thì được chuyển nguyên.
  - `ios_info_is_unchanged`: snapshot iOS 27 và iOS 17. `live_touch`, `device_video`, `video` như trước; khóa duy nhất mới là `platform == "ios"`.
  - Chữ khởi động: trích phần chọn chữ thành `fn picture_note(platform: Platform, device_video_allowed: bool) -> Option<&'static str>`.
    - iOS: ra đúng chữ hiện tại.
    - Android: `None`, không in dòng iOS 27/HEVC.
  - `stream.rs`/`events.rs`: một test cho mỗi chỗ `major_version()`. Daemon Android với Android 16 không bị coi là "iPhone iOS 1–26", nên `/video?src=device` không trả 404 vì lý do iOS.
  - Node, `feed_label_names_the_agent_on_android`: `renderFeed` với `info.platform == "android"` ra nhãn chứa "UiAutomator2" và không chứa "WDA"; với iOS thì như cũ.
- [ ] **Step 2: Chạy `cargo test -p ictl-viewer` và `node --test tests/viewer/*.test.mjs`.** Kỳ vọng: FAIL.
- [ ] **Step 3: Cài đặt.**
  - Nền tảng lấy từ snapshot viewer đã đọc: `lib.rs:344` lúc khởi động, `info_from_snapshot` cho mỗi `/api/info`.
  - Lúc khởi động mà không đọc được snapshot thì giữ chữ iOS như trước.
- [ ] **Step 4: Chạy test.** Kỳ vọng: PASS. Chạy các lệnh bắt buộc.
- [ ] **Step 5: Commit** `feat(viewer): an Android phone gets whole gestures and the agent's picture`

### Task 6: Kiểm tra trên thiết bị, CI và tài liệu

**Files:**
- Modify: `tests/device/android_ci.sh`, `tests/device/scenarios.py` (scenario mới `viewer` cho `--platform android`), `tests/device/test_*.py` (nếu thêm helper)
- Modify: `docs/decisions.md` (D32), `docs/superpowers/specs/2026-12-19-android-support-design.md` (5.13), `docs/dev/regression-cases.md`, `CHANGELOG.md`, `website/guide/instances.md` và `website/en/guide/instances.md` (một câu về control page của instance Android)

**Interfaces:**
- Consumes: Task 2–5.
- Produces: scenario `viewer`. `android_ci.sh` chạy nó khi có biến `ICTL_VIEWER`.

- [ ] **Step 1: Scenario `viewer`** (chỉ `--platform android`; bỏ qua với lý do khi không có `ICTL_VIEWER`):
  - `GET $ICTL_VIEWER/api/info` có token: `platform == "android"`, `display.id` không rỗng, `live_touch == false`.
  - `GET /stream?udid=…`: có ít nhất 5 phần JPEG trong 3 s.
  - `POST /api/tap` vào giữa ô tab của Clock, theo tọa độ lấy từ `iphone_list_elements`, kèm `view = display.id`: trả OK, và tab được chọn đổi đúng như khi chạm qua MCP.
  - `POST /api/tap` với `view` cũ hoặc sai bị từ chối "Display changed", không chạm.
- [ ] **Step 2: `android_ci.sh`.**
  - Sau khi daemon sẵn sàng, chạy viewer trên đúng socket và data dir đó. Viewer chỉ nghe ở cổng localhost; xem `iphone-control viewer --help` để chọn cờ cổng và token.
  - Xuất `ICTL_VIEWER` cùng token cho scenario.
  - Thêm `viewer` vào danh sách chạy.
  - Dừng viewer bằng PID của nó ở cuối script.
- [ ] **Step 3: Chạy `tests/device/android_ci.sh` trên máy giả lập cục bộ.** Kỳ vọng: exit 0, scenario `viewer` qua.
- [ ] **Step 4: Tài liệu.** Mỗi mục viết theo văn phong đã có ở đó.
  - D32 bằng tiếng Trung, gồm:
    - nguồn hình (MJPEG của UiAutomator2, cổng 7810, không giữ khóa);
    - lý do không chụp liên tục (khoảng 1 khung/giây, giữ khóa thiết bị);
    - `display` được công bố;
    - viewer theo `platform()`;
    - số đo của Task 1 và Task 3;
    - cái giá: agent mất UiAutomation thì hình đứng tối đa 8 s rồi nối lại; phải chờ scrcpy mới có video mượt;
    - đánh giá lại khi làm scrcpy.
  - Spec 5.13: đổi "Bản đầu: viewer dùng ảnh chụp" thành "Bản đầu: chuyển tiếp MJPEG có sẵn của UiAutomator2 (cổng 7810)", kèm ngày và lý do.
  - Regression: một dòng cho mỗi hành vi mới, gồm display được công bố, luồng không giữ khóa, luồng dừng khi đứng 8 s, viewer Android không live touch. Mỗi dòng ghi tên test của nó.
  - `CHANGELOG.md`: chỉ dòng người dùng thấy, là control page có hình sống và điều khiển được máy Android.
- [ ] **Step 5: Chạy các lệnh bắt buộc.**
- [ ] **Step 6: Commit** `test(android): the control page's picture and taps on the emulator` và `docs: D32 Android viewer`

### Task 7: Kiểm tra cuối (controller làm, không phải subagent)

- [ ] **Step 1: Máy giả lập.**
  - `cargo test -p ictl-android-daemon --test emulator -- --ignored --test-threads=1` (4/4).
  - `tests/device/android_ci.sh`.
  - Mở control page trên trình duyệt, xem hình và bấm thử vài tab của Clock.
- [ ] **Step 2: Bắt buộc trên iPhone** (vì PR đụng `ictl-viewer`): `run.py` ×5, `scenarios.py`, scenario `remote` với viewer. Kèm một lần mở control page với iPhone, xem nhãn và hình như trước. Chạy trên bản release đang cài và trên HEAD, so bằng các bước cố định tab.
- [ ] **Step 3: Pixel** (chỉ khi người dùng cho phép): đếm khung/giây của `/stream` và độ trễ của một lần chạm qua control page. Ghi vào D32. Không cài hay đổi gì trên máy.
- [ ] **Step 4: Trả lại trạng thái:** brew service chạy, chọn thiết bị `auto`, dừng mọi daemon và viewer mình bật (theo PID), dừng agent mình bật trên Pixel.
- [ ] **Step 5:** Hỏi người dùng trước khi push và mở PR lên `antran-qe/iphone-control`.
