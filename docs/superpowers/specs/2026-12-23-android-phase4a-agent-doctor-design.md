# Thiết kế: phase 4a — tự tải agent Android, `doctor` cho Android

Phần đầu của phase 4 (spec gốc: `2026-12-19-android-support-design.md`, mục 5.12, 5.15, 8). Phase 4 chia 3 PR theo quyết định của người dùng (2026-12-23):
- 4a: agent APK + `setup` + `doctor` (tài liệu này)
- 4b: mở khóa bằng mã + thông báo
- 4c: Wi-Fi bằng `adb tcpip` (cách A); wireless debugging có pairing để sau

## Mục đích

Hiện nay muốn dùng Android, người dùng phải tự tải 2 file APK của UiAutomator2 agent từ GitHub về đúng thư mục. Khi có trục trặc, `doctor` không giúp được gì vì nó báo "chỉ dùng cho iPhone". 4a bỏ bước tải tay: cài từ bản phát hành là có sẵn agent; build từ source thì `setup` tải về. 4a cũng cho `doctor` chỉ ra chỗ hỏng trên Android giống như trên iPhone.

Phát hành từ fork là việc làm sau khi xong phase 4 (người dùng, 2026-12-23).

## Mục tiêu

- Bản phát hành có sẵn 2 file APK chính thức: tar.gz (Linux, macOS), `.deb`, công thức Homebrew và `install.sh`. Daemon tự tìm thấy chúng, không cần cấu hình gì.
- Khi không tìm thấy file đi kèm bản cài (build từ source), `iphone-control setup` (phần Android) tự tải 2 file APK chính thức, đúng phiên bản và SHA-256 đã khóa trong code, vào thư mục dữ liệu.
- `iphone-control doctor` trên instance Android trả về một bản kiểm tra theo cùng định dạng với iOS (`== nhóm`, ✅/⚠️/❌, dòng `→` hướng dẫn), đủ hai ngôn ngữ.

## Ngoài phạm vi

- Thực hiện một lần phát hành từ fork, và các secret hay brew tap riêng mà việc đó cần. `release.yml` hiện dùng secret của upstream (khóa ký manifest, deploy key của tap); làm khi phát hành.
- Ký lại APK bằng keystore riêng. Các bản chính thức 7.1.11 và 10.6.6 đều ký bằng cùng khóa test AOSP (SHA-256 cert `A4:0D:…:F5:DC`), nên bản mới cài đè lên bản cũ được mà không cần ký lại. Cách này cũng không xung đột với agent Appium mà máy có thể đã cài sẵn. Mục 5.15 của spec gốc được sửa theo.
- Chế độ chạy chỉ bằng shell khi không có agent (người dùng không chọn).
- Mở khóa, thông báo, Wi-Fi (thuộc 4b, 4c).

## Phản mục tiêu

- Dùng một file APK chưa khớp SHA-256, hoặc để lại một file tải dở mà daemon tưởng là dùng được.
- `doctor` hay `setup` thay đổi cài đặt trên máy: developer options, stay awake, pin, khóa màn hình. Chúng chỉ đọc và hướng dẫn.
- Đổi file trong các đường dẫn iOS ở mục 5.0 của spec gốc, hoặc đổi output `doctor` của iOS.

## Các hướng đã cân nhắc (APK đến máy người dùng bằng cách nào)

1. Chỉ đóng gói vào bản phát hành. Bản build từ source (cách đang test hiện nay) vẫn phải tải tay.
2. Chỉ tải trong `setup`. Người cài từ bản phát hành vẫn cần mạng và một bước thêm.
3. **Cả hai** (người dùng chọn, 2026-12-23). Bản phát hành có sẵn file. `setup` tải khi không tìm thấy file nào dùng được.
4. Daemon tự tải khi thiếu file. Đây là truy cập mạng ngầm, người dùng không thấy, và proxy hay lỗi mạng chỉ hiện ra trong log. Bỏ: daemon chỉ báo thiếu file và chỉ sang `setup`.

## Thiết kế

### Đóng gói vào bản phát hành

- `release.yml` tải 2 file APK từ URL release chính thức của Appium, kiểm tra với SHA-256 trong code (một nguồn duy nhất: `ictl-android` `agent.rs`), sai thì job thất bại. Kèm theo file LICENSE (Apache-2.0) của appium-uiautomator2-server.
- Chỗ đặt file, cùng một tên thư mục `android-agent/` chứa `server.apk`, `test.apk`, `LICENSE`:
  - tar.gz (Linux, macOS): phẳng, cạnh file `iphone-control`, với tên `uiautomator2-server.apk`, `uiautomator2-server-test.apk`, `uiautomator2-server-LICENSE`. `install.sh` và `iphone-control update` từ chối thư mục con trong file nén nhưng bỏ qua file phẳng lạ (kế hoạch, Ruling P1). `install.sh` chép chúng vào thư mục cài như dưới đây;
  - `.deb`: `/usr/share/iphone-control/android-agent/`;
  - Homebrew: `pkgshare/"android-agent"`;
  - `install.sh` (`packaging/installer.py`): giải nén thêm thư mục này, hiện nó chỉ lấy `iphone-control` và `env.example`, vào `<prefix>/share/iphone-control/android-agent/`. Thay từng file đi kèm một (tên tạm cùng thư mục rồi `os.replace`), không đụng phần còn lại của thư mục: với prefix mặc định `~/.local`, thư mục này chính là `android-agent/` của thư mục dữ liệu, nơi `setup` để `v<version>/`. Gỡ cài chỉ xóa các file đi kèm.
- Daemon và `setup` tìm file theo thứ tự:
  1. biến môi trường `U2_SERVER_APK` và `U2_TEST_APK`;
  2. thư mục dữ liệu (file `setup` đã tải, như hiện nay);
  3. thư mục đi kèm bản cài, tính từ đường dẫn thật của file chạy (đã resolve symlink): `<bin>/android-agent/`, rồi `<bin>/../share/iphone-control/android-agent/`.

  File tìm thấy vẫn được kiểm tra SHA-256 như hiện nay trước khi cài lên máy.
- Kiểm tra trong CI mà không cần phát hành: tách các bước tải và đặt file thành một script trong `packaging/` (cùng chỗ với `release.py`), có test Python. Job `packages` trong `ci.yml` đã build gói thì chạy thêm script đó và kiểm tra gói có `android-agent/`.
- `THIRD_PARTY.md` và `docs/licensing.md` ghi rõ APK được phân phối kèm bản cài.

### Tải agent (`setup`, khi không tìm thấy file)

- Nguồn: URL release chính thức đang có trong `android_setup.rs` (`release_url`). Phiên bản lấy từ `AGENT_VERSION`, hash lấy từ `SERVER_APK_SHA256` và `TEST_APK_SHA256`. Chỉ dùng HTTPS, URL cố định trong code.
- Khi nào tải: trong bước Android của `setup`, chỉ khi không tìm thấy file dùng được ở cả ba chỗ trên. File nào đã có và khớp SHA-256 thì bỏ qua. File thiếu hoặc sai hash thì tải lại.
- Có hỏi trước, vì đây là truy cập mạng. Câu hỏi ghi rõ tên file, nguồn và dung lượng (khoảng 18 MB), ví dụ "Tải agent Android (~18 MB) từ GitHub appium? [Y/n]".
- `setup` luôn chạy tương tác trong terminal (`need_terminal`), nên lúc nào cũng hỏi được. Không thêm cờ bỏ qua câu hỏi.
- Ghi file an toàn: tải vào file tạm cùng thư mục, kiểm tra SHA-256, rồi mới đổi tên thành `server.apk` và `test.apk`. Sai hash thì xóa file tạm và báo lỗi kèm hash thật.
- Proxy và HTTP client: dùng lại cấu hình proxy và client `reqwest` mà `setup` và `ictl-update` đang dùng.
- Tải không được (mất mạng, bị chặn): `setup` in hướng dẫn tải tay như hiện nay, gồm URL, thư mục đích và hash.
- Biến môi trường `U2_SERVER_APK` và `U2_TEST_APK` vẫn được ưu tiên như hiện tại. Đường dẫn do người dùng chỉ định thì không tải đè.

### `doctor` cho Android

- `main.rs` bỏ `doctor` khỏi danh sách lệnh chỉ dành cho iOS. Daemon Android trả lời `Request::Doctor`, hiện đang bị từ chối trong `dispatch.rs`.
- Các nhóm và mục kiểm tra (chỉ đọc):
  1. **adb:** tìm thấy `adb` và adb server đang chạy. Nếu không: cách cài (Homebrew `android-platform-tools`, Linux `adb`).
  2. **Thiết bị:** có thiết bị dùng được. Các trạng thái `unauthorized`, `no permissions` và `offline`, mỗi trạng thái có hướng dẫn riêng (`no permissions` là udev trên Linux). Với emulator thì hiện tên AVD. Không thấy thiết bị nào thì hướng dẫn bật USB debugging.
  3. **Agent:** 2 file APK có mặt và khớp SHA-256 (nếu không: `setup`). Agent đã cài trên máy và đúng phiên bản. Agent đang chạy và `/status` trả lời được. Kèm lỗi lần khởi động gần nhất nếu có.
  4. **Cài đặt trên máy** (thông tin, ⚠️ chứ không ❌): "Stay awake" đang tắt. Khóa màn hình có mã, kèm ghi chú rằng tự mở khóa đến ở 4b. Thời gian chờ cho phép adb.
  5. **Theo hãng** (từ `OemProfile`, dạng dữ liệu): với Samsung là lời hướng dẫn về Auto Blocker và "Never sleeping apps". Hai mục này chỉ là hướng dẫn, không phải trạng thái đọc được, và ghi rõ "chưa kiểm chứng trên máy". Hãng không có profile thì ghi rõ là đang dùng profile `generic`.
- Không lấy được thông tin của một mục (ví dụ máy vừa rút) thì báo ⚠️ cho riêng mục đó, không làm hỏng cả bản báo cáo.
- Định dạng, biểu tượng và cách dịch giống `ictl-daemon/src/doctor.rs`, nhưng code nằm trong `ictl-android-daemon`. Không sửa crate iOS.

## Kiểm thử

- Đóng gói:
  - test Python cho script đặt APK (hash sai thì dừng, đúng chỗ cho từng kiểu gói);
  - CI kiểm tra tar.gz, `.deb` và gói của `install.sh` có `android-agent/`;
  - unit test thứ tự tìm file, gồm file chạy qua symlink như brew.
- Unit test:
  - tải có SHA đúng, SHA sai và tải dở (file tạm bị xóa, không có `server.apk`);
  - bỏ qua file đã khớp;
  - không đè đường dẫn do biến môi trường chỉ định;
  - dùng HTTP giả hoặc server cục bộ, không gọi GitHub trong test.
- Test cho `doctor`: mỗi nhóm với adb giả (`fake_adb`), có các trạng thái: không có thiết bị, unauthorized, offline, agent thiếu, agent sai phiên bản, agent chạy, emulator, Samsung. Test cả hai ngôn ngữ.
- Test khóa output `doctor` của iOS không đổi. Đường dẫn iOS không đổi (`git diff`).
- Trên máy:
  - emulator: `setup` tải thật vào một thư mục dữ liệu tạm, `doctor` khi agent chạy và khi agent dừng;
  - Pixel: chỉ chạy `doctor`, cần người dùng cho phép.
- Regression case mới cho: tải dở, sai hash, `doctor` Android.

## Để builder quyết

- Tên hàm, module và cấu trúc dữ liệu của bản báo cáo.
- Cách đọc "Stay awake" và thời gian chờ adb, bằng `settings get` (chỉ đọc).
- Thứ tự chính xác các dòng trong từng nhóm.
