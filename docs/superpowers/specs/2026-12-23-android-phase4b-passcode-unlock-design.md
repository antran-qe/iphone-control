# Thiết kế: phase 4b — tự mở khóa Android bằng PIN

Spec gốc: `docs/superpowers/specs/2026-12-19-android-support-design.md` (mục 5.8 Khóa và mở khóa, 5.17 Bảo mật, giai đoạn 4).
Phase 4 chia ba PR: 4a (APK + setup + doctor, đã merge #12), **4b (bản này)**, 4c (Wi-Fi qua `adb tcpip`).
Ngay sau 4b là một PR thông báo riêng: daemon Android gửi thông báo, và thêm Slack (Incoming Webhook) cho cả iOS lẫn Android. PR đó không thuộc bản này.

## Mục đích

Agent QA chạy không người trông trên máy Android có khóa màn hình. Hiện nay, gặp máy có passcode, daemon Android từ chối mọi tool cần thao tác, nên phải có người mở khóa tay. iOS đã tự mở khóa được bằng mã người dùng lưu (mặc định tắt, D8). Bản này làm điều tương tự cho Android, với mức an toàn tương đương iOS: không bao giờ làm máy đếm thêm lần nhập sai vì lỗi của mình.

## Mục tiêu

- Máy Android khóa bằng **PIN số** được tự mở khóa trước khi tool thao tác, nếu người dùng đã lưu mã cho đúng máy đó.
- Lưu, xóa mã và bật lại tự mở khóa bằng đúng các lệnh của iOS: `passcode set|clear`, `unlock-reset`. `setup` trên Android có bước passcode (tùy chọn, mặc định không).
- Nhập sai, hoặc có lỗi giữa chừng mà không chắc mã đã được gửi hay chưa, thì tắt tự mở khóa cho riêng máy đó, cho đến khi người dùng bật lại. Đây là cơ chế của `ictl-unlock`, dùng chung với iOS.
- `doctor` nói rõ máy đã có mã chưa và tự mở khóa có đang bị tắt không.

## Ngoài phạm vi

- Mật khẩu chữ và hình vẽ (pattern): để sau. Gặp hai loại này thì từ chối như hiện nay và nói rõ lý do.
- Thông báo (Bark/Telegram/Slack): PR ngay sau 4b.
- Máy vừa khởi động lại, chưa mở khóa lần nào (BFU): luôn cần người mở tay, giống iOS.
- Profile công việc, nhiều user, khóa riêng của app.
- Màn hình khóa của Samsung, Xiaomi và các hãng khác: chưa kiểm chứng. Nếu cây UI không khớp mẫu đã biết thì từ chối, không đoán.

## Phản mục tiêu

- Không bao giờ thử lại sau khi đã gửi đủ mã (Enter hoặc tự xác nhận). Android khóa tạm sau 5 lần sai, có máy còn xóa dữ liệu sau nhiều lần sai.
- Không gõ bất kỳ số nào khi không chắc đang ở đúng ô PIN của màn hình khóa.
- Mã không bao giờ xuất hiện trong log, task log, câu trả lời MCP, thông báo lỗi, test, fixture hay tài liệu.
- Không thử nhập sai trên máy thật, kể cả để test. Đường nhập sai chỉ test bằng fake.
- Không chạm vào màn hình khóa của emulator trên máy dev. Emulator đó có PIN mà mình không biết.

## Các hướng đã cân nhắc (gõ PIN thế nào)

| Hướng | Cách làm | Được | Mất |
|---|---|---|---|
| A | Gửi cả mã một lệnh (`input text <PIN>` + `ENTER`) | Nhanh, đơn giản | Không biết máy nhận đủ mấy số. Nuốt một số là thành một lần nhập sai |
| B | Chạm từng phím số theo tọa độ lấy từ cây UI | Đếm được từng số | Phụ thuộc giao diện từng hãng, cần tọa độ đúng |
| **C (chọn)** | Gửi từng số bằng phím cứng (`KEYCODE_0`…`9`), sau mỗi số đếm chấm trong ô PIN | Đếm được từng số, không cần tọa độ, giống quy trình iOS | Cần đọc được ô PIN qua cây UI |

Người dùng chọn C. Thử trên Pixel 8a (Android 16), chỉ đọc cộng một số đã xóa, cho thấy:
- Mở bàn phím PIN: đánh thức rồi vuốt lên **từ giữa màn hình** (khoảng 62% → 12% chiều cao, 100 ms). `wm dismiss-keyguard` chỉ hiện màn hình chờ vân tay (`alternate_bouncer`) trên máy có cảm biến vân tay dưới màn hình. Vuốt từ sát đáy rơi vào vùng cử chỉ điều hướng và không mở được.
- Cây UI của SystemUI có:
  - `com.android.systemui:id/pinEntry`: `EditText`, `password=true`, `content-desc="PIN area"`;
  - `key0`…`key9`, `delete_button`, `key_enter`;
  - `bouncer_primary_message_area` với chữ "Enter PIN".
- Mỗi số gửi bằng `KEYCODE_n` làm `pinEntry.text` thêm một `•`. `KEYCODE_DEL` bớt một. Gửi một số rồi xóa không tính là lần nhập sai: dòng thông báo vẫn là "Enter PIN".
- PIN 4 số cần Enter. Pixel chỉ tự xác nhận khi PIN có từ 6 số trở lên và người dùng bật tùy chọn đó.

## Thiết kế

### Lưu mã

- Dùng chung file với iOS: `<data root>/secrets/passcodes/<NAME>`. NAME là id thiết bị Android (serial `ro.serialno`, hoặc `emulator:<AVD>`) đi qua đúng quy tắc tên của iOS (`passcode_name`: chữ, số và `-` viết hoa, ký tự khác thành `_`). Nội dung chỉ có các chữ số, quyền 0600. Mã là của từng thiết bị, không bao giờ dùng chung giữa hai máy (5.17).
- CLI ghi và xóa qua các hàm có sẵn của `ictl_daemon::Config` (`write_passcode`, `clear_passcode`, `clear_all_passcodes`, khóa `passcodes_lock`), gọi với id Android. Không sửa crate iOS.
- Daemon Android chỉ đọc file. Tên file tính bằng một hàm của chính nó, và có test ghim rằng hàm này cho cùng tên với iOS. Đọc lại mỗi lần cần mở khóa, không cache mã trong bộ nhớ lâu hơn một lần mở khóa.
- `passcode set` trên Android: chỉ nhận PIN từ 4 đến 16 chữ số. Nhập ẩn hai lần như iOS.
- **Thiết bị đích (quyết định của mình, ghi để bạn kiểm):** id phải trùng đúng id daemon dùng, nếu không mã nằm ở file daemon không bao giờ đọc, hoặc lưu nhầm máy.
  - Daemon Android đang chạy: CLI hỏi daemon thiết bị đang điều khiển (qua request trạng thái có sẵn) và dùng id đó.
  - Daemon không chạy: CLI dò qua adb bằng đúng hàm tính id mà daemon dùng (cùng code trong `ictl-android`, không viết lại).
  - Có nhiều máy mà không có `--device`: từ chối, liệt kê id để chọn. Không có máy nào: từ chối.
  - `--device` chỉ nhận id, giống iOS. Id không khớp máy nào đang cắm thì từ chối với `set`; `clear` và `unlock-reset` vẫn nhận (để dọn mã của máy đã rút).
  - Lời nhắc trước khi nhập mã in ra máy đích (model + id đã che bớt) để người dùng thấy đúng máy.
- `passcode clear --all` xóa mã của mọi thiết bị trên cả hai nền tảng, vì thư mục dùng chung. Lời nhắc nói rõ điều đó.

### Tắt tự mở khóa khi có lỗi

- Dùng `ictl_unlock::DisableStore` như thư viện, cùng thư mục với iOS (`<root>/secrets/unlock-disabled`, shadow `<root>/logs/UNLOCK-DISABLED`), với id Android làm tên bản ghi. Thêm `ictl-unlock` vào dependency của `ictl-android-daemon`.
- **Thay đổi duy nhất ở `ictl-unlock` (người dùng chọn):** `DeviceFlag::disable` và `DeviceFlag::clear` đổi từ `pub(crate)` thành `pub`. Thân hàm, định dạng file và hành vi iOS không đổi. Cách khác đã cân nhắc và bỏ: daemon Android tự ghi file cờ (chép định dạng, dễ lệch với iOS, yếu phần "đọc không được thì coi như tắt"); dùng chung cả `ictl_unlock::ensure_unlocked` (gắn chặt với màn hình khóa iPhone). Check "iOS paths unchanged" trong CI sẽ báo `ictl-unlock` đổi; PR ghi rõ lý do. Vì hành vi iOS không đổi nên không cần chạy lại bộ test trên iPhone; `cargo test` của `ictl-unlock` vẫn phải xanh.
- `unlock-reset [--device]` trên Android gỡ bản ghi của máy đó: bỏ `UnlockReset` và `UnlockResetDevice` khỏi danh sách từ chối của daemon Android, và trả lời bằng `DisableStore::reset(id)`.

### Quy trình mở khóa

Chạy trong `ensure` (`crates/ictl-android-daemon/src/unlock.rs`), ở đúng chỗ hiện nay từ chối vì có passcode, và chỉ khi đủ cả bốn điều kiện:
1. tool cần thao tác (`Use::Input`) hoặc cần nhìn (`Use::Look`);
2. máy đang khóa thật, không phải `uncertain`;
3. có file mã cho thiết bị đang điều khiển;
4. `DeviceFlag::is_disabled()` là false.

Thiếu bất kỳ điều kiện nào thì hành vi giữ như hiện nay.

1. **BFU:** `am get-started-user-state 0` (hoặc cách tương đương builder chọn) cho biết user chưa mở khóa từ lúc khởi động. Nếu vậy thì từ chối: "máy vừa khởi động lại, cần mở khóa tay một lần". Không gõ gì.
2. **Đánh thức và mở bàn phím PIN:** `KEYCODE_WAKEUP`, chờ khoảng 0,6 s, rồi vuốt lên từ giữa màn hình. Đọc cây UI qua agent.
   - Nhận diện bàn phím PIN bằng `pinEntry` (`EditText`, `password=true`) của package `com.android.systemui`, cùng đủ `key0`…`key9`. Chưa thấy thì vuốt lại một lần. Vẫn không thấy thì từ chối, không gõ gì, không ghi bản ghi.
   - Thấy ô mật khẩu chữ hoặc hình vẽ thì từ chối: "chỉ tự mở khóa được PIN".
   - Dòng thông báo của bouncer cho thấy máy đang bị khóa tạm ("Try again in …", builder chọn cách nhận diện sao cho không phụ thuộc ngôn ngữ, ví dụ ô PIN bị tắt hoặc thiếu phím) thì từ chối, không gõ gì.
3. **Dọn ô PIN:** đếm `•` trong `pinEntry.text`. Còn số sót thì `KEYCODE_DEL` cho đến 0, tối đa (số chấm + 2) lần, rồi đọc lại. Không về 0 thì từ chối, không gõ gì.
4. **Gõ từng số:** số thứ k gửi `KEYCODE_<d>`, rồi đọc lại ô PIN, phải đúng k chấm. Trước khi gửi **số thứ hai**, ghi bản ghi tắt (`DeviceFlag`, ghi xuống đĩa trước khi trả về), giống iOS: từ số thứ hai trở đi, một lần gõ có thể là lần gửi đủ mã.
   - Lệch số chấm mà chắc mã chưa được gửi (bouncer vẫn còn, ít hơn k chấm): xóa về 0, gỡ bản ghi nếu gỡ được, rồi từ chối. Không tính là nhập sai, không thử lại trong lần gọi này.
   - Không chắc, ví dụ bouncer biến mất giữa chừng hoặc đọc cây lỗi: giữ bản ghi, rồi kiểm tra trạng thái khóa. Đã mở thì gỡ bản ghi. Vẫn khóa thì giữ bản ghi và từ chối.
5. **Gửi:** đủ số mà bouncer còn thì `KEYCODE_ENTER`. Bouncer đã tự đóng, tức tự xác nhận, thì bỏ qua bước này.
6. **Xác nhận:** hỏi trạng thái khóa nhiều lần trong khoảng 2 s.
   - Mở được: gỡ bản ghi, đặt `unlocked_at`, và câu trả lời của tool ghi "đã mở khóa bằng mã, mất X s" như iOS.
   - Vẫn khóa: coi là mã sai, giữ bản ghi. Từ chối với lời nhắc kiểm tra mã (`passcode set`), rồi `unlock-reset`.
7. Mọi bước đều có timeout ngắn. Chỉ mở khóa một lần cho mỗi request. Trong thời gian `PASSCODE_RECHECK` sau một lần thất bại thì không thử lại, cũng không đánh thức lại.

Gõ phím dùng lệnh shell một phím một lần (`input keyevent KEYCODE_5`). Không bao giờ ghép cả mã vào một dòng lệnh, để mã không nằm trọn trong một tiến trình hay log nào của adb. Đọc cây UI qua agent. Agent không chạy thì từ chối, không gõ mù.

### Bề mặt người dùng

- `passcode`, `unlock-reset`: CLI không còn từ chối trên Android (`refuse_on_android`).
- `setup` trên Android: thêm `Step::Passcode` sau bước điện thoại. Lời nhắc về rủi ro dùng đúng câu của iOS: ai đăng nhập được máy này, hoặc gọi được MCP này, đều mở được khóa điện thoại. Mục `--reconfigure` cũng có passcode cho Android.
- `doctor` (nhóm "Device settings"), thay dòng "auto-unlock sẽ có sau" của 4a:
  - ✅ đã lưu mã, tự mở khóa đang bật;
  - ❌ tự mở khóa đang bị tắt do lỗi trước đó → `unlock-reset`;
  - ℹ️ chưa lưu mã (máy có passcode) → `passcode set`.
- Thông điệp từ chối khi có passcode mà chưa lưu mã: thêm gợi ý `iphone-control passcode set`.
- Tài liệu: trang passcode trên website (zh + en) thêm phần Android. `SECURITY.md` thêm một câu về mã Android. Thêm regression case và dòng CHANGELOG.

## Kiểm thử

- **Fake:** `ictl-android` fake device mô phỏng bouncer:
  - một `pinEntry` có số chấm theo phím gửi;
  - kịch bản nuốt phím, kịch bản bouncer đóng giữa chừng;
  - mã đúng thì mở, mã sai thì vẫn khóa;
  - BFU, pattern, bị khóa tạm.

  Các test ghim:
  - không có số nào được gửi trước khi thấy bàn phím PIN;
  - bản ghi tắt có trước số thứ hai;
  - không thử lại sau Enter;
  - mã sai giữ bản ghi;
  - nuốt phím trước khi gửi thì không tính là lần nhập sai và gỡ được bản ghi;
  - mã không có trong bất kỳ log hay câu trả lời nào (kiểm bằng cách bắt log trong test);
  - tên file mã trùng với quy tắc của iOS.
- **CLI:** `passcode set|clear` và `unlock-reset` trên Android ghi, xóa đúng file theo id Android (thư mục tạm).
- **Máy thật:** chỉ trên Pixel, và chỉ khi người dùng đồng ý.
  1. Người dùng tự chạy `passcode set` cho Pixel. Controller không thấy và không gõ mã.
  2. Khóa máy bằng nút nguồn hoặc `KEYCODE_SLEEP`.
  3. Gọi một tool thao tác qua daemon của nhánh, rồi đo thời gian mở khóa (mục tiêu dưới khoảng 5 s).
  4. Thử thêm: máy đã mở sẵn thì không làm gì; máy ở màn hình chờ vân tay thì vẫn mở được.
  5. Không thử mã sai, không thử BFU trên máy thật.
- **Emulator:** không đụng tới màn hình khóa. Gate emulator hiện có phải vẫn xanh.
- **iOS:** các crate iOS không đổi, trừ hai chữ `pub` ở `ictl-unlock` nêu trên. Test của `ictl-unlock` và `ictl-wda` phải xanh.

## Để builder quyết

- Cách nhận diện BFU và bị khóa tạm sao cho không phụ thuộc ngôn ngữ. Có thể dùng thêm `dumpsys`; ghi lại lý do chọn.
- Thời gian chờ cụ thể (sau wake, sau vuốt, giữa hai lần đọc, xác nhận), miễn là chuỗi mở khóa trên Pixel dưới khoảng 5 s.
- Đọc cây bằng toàn bộ tree của agent, hay một truy vấn hẹp hơn nếu agent hỗ trợ.
- Cấu trúc module: một `unlock/pin.rs` riêng hay nằm trong `unlock.rs`.
- Chữ của `doctor`: daemon chỉ biết máy có passcode sau một lần bị từ chối (`passcode_seen`), nên dòng ℹ️ "chưa lưu mã" chỉ hiện khi đã biết máy có passcode.

## Quyết định của người viết (để người dùng kiểm)

- Thiết bị đích của `passcode`/`unlock-reset` (mục Lưu mã).
- Số chấm nhiều hơn số đã gửi (máy tự lặp phím): coi là "không chắc" ở bước 4, giữ bản ghi nếu đã ghi, không gửi thêm số, xóa về 0 nếu bouncer còn, rồi từ chối.
- `unlock-reset` chạy đúng lúc daemon đang mở khóa: gỡ bản ghi như iOS; lần mở khóa đang chạy vẫn kết thúc theo quy trình của nó (có thể ghi lại bản ghi nếu nó thất bại).
