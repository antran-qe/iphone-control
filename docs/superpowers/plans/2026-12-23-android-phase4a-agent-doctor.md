# Android phase 4a (agent APK trong bản phát hành và từ `setup`, `doctor` cho Android) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Không ai phải tự tải APK agent nữa: bản cài có sẵn, bản build từ source thì `setup` tải về. `iphone-control doctor` chạy được trên instance Android, chỉ đọc, cùng định dạng với iOS.

**Architecture:**
- **Tìm APK.** Một hàm trong `ictl-android-daemon` `config.rs` chọn cặp APK. Thứ tự: biến môi trường → thư mục dữ liệu → file đi kèm bản cài, tính từ đường dẫn thật của file chạy. Cặp được chọn là cặp đầu tiên mà cả hai file khớp SHA-256. Daemon, `setup` và `doctor` cùng dùng hàm này.
- **Bản phát hành.** Script `packaging/android_agent.py` tải và kiểm tra APK. `release.yml` và `ci.yml` gọi nó. Trong file nén `.tar.gz`, các file APK nằm **phẳng**, cạnh `iphone-control`. `install.sh` (`installer.py`) và trình tự cập nhật (`ictl-update` `archive::extract`) đều từ chối thư mục con, nhưng bỏ qua file phẳng lạ. Vì vậy file nén mới vẫn cập nhật được mà không phải sửa trình tự cập nhật. Bản thiết kế ghi `android-agent/` trong file nén; kế hoạch này sửa lại, xem Ruling P1.
- **`setup`.** Chỉ tải khi không có cặp nào dùng được. Có hỏi trước, ghi qua file tạm, kiểm tra hash rồi mới đổi tên.
- **`doctor`.** Code nằm trong `ictl-android-daemon`, gồm một hàm thuần định dạng báo cáo và phần thu thập. Phần thu thập chia làm hai: phần của máy chủ (adb) chạy trước khi giữ khóa thiết bị, phần của thiết bị chạy trong khóa. CLI bỏ `doctor` khỏi danh sách lệnh chỉ dành cho iOS.

**Tech Stack:** Rust (tokio, `reqwest` đã có qua `ictl-update`, `sha2`), Python 3 cho `packaging/`, GitHub Actions, cargo-deb, Homebrew formula.

**Spec:** `docs/superpowers/specs/2026-12-23-android-phase4a-agent-doctor-design.md` (đã duyệt 2026-12-23). Spec gốc là `docs/superpowers/specs/2026-12-19-android-support-design.md`, các mục 5.0, 5.12, 5.15 và 5.16.

## Global Constraints

- Không đổi file nào trong các đường dẫn iOS: `crates/ictl-daemon crates/ictl-device crates/ictl-wda crates/ictl-ax crates/ictl-sign crates/ictl-unlock crates/ictl-webinspector crates/ictl-video`. Kiểm tra bằng `git diff --quiet main -- <các đường dẫn đó>`.
- `ictl-update` dùng chung cho iOS. Chỉ được đổi một chỗ: export client và hàm tải (Task 2). Không đổi hành vi cập nhật. Test mới cho `archive::extract` được phép.
- Không thêm crate phụ thuộc mới (D9). Chỉ dùng thư viện chuẩn trong `packaging/*.py`.
- Phiên bản và SHA-256 của agent chỉ có một nguồn: `crates/ictl-android/src/agent.rs` (`AGENT_VERSION = "10.6.6"`, `SERVER_APK_SHA256`, `TEST_APK_SHA256`). Script Python đọc từ file này, không chép lại giá trị.
- URL tải: `https://github.com/appium/appium-uiautomator2-server/releases/download/v{AGENT_VERSION}/{name}`. Hai tên file là `appium-uiautomator2-server-v{AGENT_VERSION}.apk` và `appium-uiautomator2-server-debug-androidTest.apk`. Đã có trong `android_setup.rs` `release_url` và `agent_files`.
- Tên file APK trong file nén (phẳng): `uiautomator2-server.apk`, `uiautomator2-server-test.apk`, `uiautomator2-server-LICENSE`.
- Thư mục cài đặt: `share/iphone-control/android-agent/`, chứa `server.apk`, `test.apk`, `LICENSE`.
  - `.deb`: `/usr/share/iphone-control/android-agent/`
  - brew: `pkgshare/"android-agent"`
  - `install.sh`: `<prefix>/share/iphone-control/android-agent/`
- `doctor` và `setup` chỉ đọc trên thiết bị. Cấm `locksettings`, `settings put` và mọi lệnh đổi cài đặt. Đọc thì dùng `settings get`, `dumpsys package`, `getprop`.
- Mọi chữ hiện cho người dùng đều có hai ngôn ngữ: `ictl_l10n::tr!` / `trf!`.
- Định dạng `doctor` giống `crates/ictl-daemon/src/doctor.rs`:
  - dòng nhóm `== <tên nhóm>`;
  - mỗi mục bắt đầu bằng `✅ ` / `⚠️ ` / `❌ ` / `ℹ️ `;
  - dòng hướng dẫn bắt đầu bằng `\n     → `.
- Test không gọi mạng: HTTP được tiêm vào hoặc giả lập, adb dùng `fake_adb`.
- Commit bằng danh tính git của người dùng, không có dòng attribution nào. Mỗi task commit riêng.
- Gate trước mỗi commit, chạy những lệnh liên quan; toàn bộ chạy ở Task 6:
  - `cargo fmt -p ictl-android -p ictl-android-daemon -p ictl-update -p iphone-control -- --check`
  - `cargo clippy --workspace --all-targets --all-features --locked -- -D warnings`
  - `cargo test -p <crate> --all-features --locked`
  - `python3 tests/check_regression_cases.py`
  - `python3 packaging/test_installer.py`, `python3 packaging/test_android_agent.py`

## Review Focus

1. **File nén phải phẳng.** Một entry `android-agent/…` làm `install.sh` và `iphone-control update` thất bại, với cả người dùng iOS. Test ở Task 3: `installer.py` cài được file nén có các entry agent; `ictl-update` `extract` chấp nhận chúng và chỉ lấy `iphone-control`.
2. **Tải dở hoặc sai hash không được để lại `server.apk` hay `test.apk`.** Test ở Task 2.
3. **`doctor` khi adb server không chạy, không có thiết bị, hoặc adb treo** phải trả lời trong khoảng 10 s, lỗi riêng cho từng mục, không treo. Test ở Task 5 dùng `FakeAdb::silent()`.
4. **Gọi file chạy qua symlink** (brew: `/opt/homebrew/bin/iphone-control` → `Cellar/…/bin/iphone-control`) vẫn tìm thấy `pkgshare`. Test ở Task 1 dùng symlink thật trong thư mục tạm.
5. **APK đi kèm cũ sau `iphone-control update`** (bản `install.sh`, trình tự cập nhật chỉ thay file chạy): khi `AGENT_VERSION` đổi thì hash không khớp, nên bỏ qua cặp đó và dùng thư mục dữ liệu. `doctor` khi đó bảo chạy `setup`. Test ở Task 1 (bỏ qua cặp sai hash) và Task 4 (lời khuyên).

## Rulings đã có

- **P1:** Trong file nén `.tar.gz`, APK nằm phẳng với tên cố định, không trong thư mục `android-agent/` như bản thiết kế ghi. Lý do: `installer.py` `extract` và `ictl-update` `archive::extract` từ chối entry có thư mục con, nhưng bỏ qua file phẳng lạ. Cái giá nếu sai: người giải nén tay phải tìm file theo tên. Hàm tìm APK có xét cả chỗ này.
- **P2:** Trình tự cập nhật không cập nhật APK đi kèm trong 4a. Khi `AGENT_VERSION` đổi, bản `install.sh` sau khi cập nhật dùng thư mục dữ liệu, và `doctor` bảo chạy `setup` một lần. Cái giá: một bước tay hiếm khi xảy ra. Đổi trình tự cập nhật thì chạm vào đường cập nhật của iOS.
- **P3:** "Có mã khóa màn hình" lấy từ `Inner.unlock.passcode_at`, tức lần mở khóa gần nhất thấy có mã. Không đọc bằng lệnh nào, vì cấm `locksettings`. Chưa biết thì không in dòng này.

---

### Task 1: Chọn cặp APK của agent

**Files:**
- Modify: `crates/ictl-android-daemon/src/config.rs`; thay `agent_apks` (dòng 45–52), `from_env_with`, test trong cùng file
- Modify: các chỗ tạo `Config` trong test có trường mới: `crates/ictl-android-daemon/tests/server.rs`, `tests/emulator.rs`, `src/registry.rs`, `src/core/tests.rs`, `src/select/tests.rs`, `src/dispatch/tests.rs`

**Interfaces:**
- Produces:
  - `pub const BUNDLED_SERVER: &str = "uiautomator2-server.apk"`
  - `pub const BUNDLED_TEST: &str = "uiautomator2-server-test.apk"`
  - `pub const SHARE_AGENT_DIR: &str = "share/iphone-control/android-agent"`
  - `pub enum ApkSource { Env, DataDir, Bundled(PathBuf), Missing }`, derive Debug, Clone, PartialEq, Eq. `Bundled` mang thư mục chứa file. `Missing` nghĩa là không có cặp nào khớp hash, và đường dẫn trả về là cặp trong thư mục dữ liệu, chỗ mà `setup` sẽ tải về.
  - `pub fn data_agent_apks(root: &Path) -> (PathBuf, PathBuf)`, tức `<root>/android-agent/v<AGENT_VERSION>/{server,test}.apk` như hiện nay
  - `pub fn find_agent_apks(root: &Path, server_env: Option<String>, test_env: Option<String>, exe: Option<&Path>) -> ((PathBuf, PathBuf), ApkSource)`
  - Trường mới `Config::agent_source: ApkSource`; `Config::agent_apks` giữ nguyên kiểu
  - `pub fn current_exe_resolved() -> Option<PathBuf>`, tức `std::env::current_exe()` rồi `canonicalize`

- [ ] **Step 1: Viết test (thất bại)** trong `config.rs` `mod tests`. Mỗi test tạo thư mục tạm, ghi các file "APK" giả, và gọi qua một biến thể có hash tiêm vào: `find_agent_apks_with(…, hashes: (&str, &str))`. Biến thể này là `pub(crate)`; hàm public gọi nó với `SERVER_APK_SHA256` và `TEST_APK_SHA256`.
  - `env_wins_even_when_its_files_are_wrong`: đặt `server_env` thì trả về đúng đường dẫn đó, với `ApkSource::Env`, không đọc file nào khác.
  - `data_dir_pair_is_used_when_both_match`: trả về `ApkSource::DataDir`.
  - `bundled_next_to_the_binary`: `exe=<d>/bin/iphone-control`, file `BUNDLED_SERVER` và `BUNDLED_TEST` nằm ở `<d>/bin/`. Kết quả là `Bundled(<d>/bin)`.
  - `bundled_in_share_through_a_symlink`: file chạy thật ở `<d>/Cellar/x/bin/iphone-control`, có `<d>/Cellar/x/share/iphone-control/android-agent/{server,test}.apk`. Gọi qua symlink `<d>/bin/iphone-control` đã được `canonicalize`. Kết quả là `Bundled(<d>/Cellar/x/share/iphone-control/android-agent)`.
  - `a_pair_with_a_wrong_hash_is_skipped`: thư mục dữ liệu sai hash, file đi kèm đúng thì dùng file đi kèm. Tất cả đều sai thì trả về `(data_agent_apks(root), ApkSource::Missing)`.
  - `only_one_file_of_a_pair_is_not_a_pair`: chỉ có file server thì không chọn cặp đó.
  - Thứ tự xét file đi kèm: `<exe_dir>/{BUNDLED_SERVER,BUNDLED_TEST}` trước, rồi `<exe_dir>/../SHARE_AGENT_DIR/{server,test}.apk`.
- [ ] **Step 2:** `cargo test -p ictl-android-daemon --locked config::` sẽ FAIL, vì các hàm chưa có.
- [ ] **Step 3: Cài đặt.**
  - So hash bằng `ictl_android::agent::verify_apk`.
  - `from_env_with` gọi `find_agent_apks(&layout.root, env U2_SERVER_APK, env U2_TEST_APK, current_exe_resolved().as_deref())` và lưu cả hai trường.
  - Các chỗ tạo `Config` trong test dùng `agent_source: ApkSource::DataDir`.
  - Doc comment của `agent_apks` ghi lại thứ tự tìm.
- [ ] **Step 4:** `cargo test -p ictl-android-daemon --all-features --locked` PASS. Clippy sạch.
- [ ] **Step 5: Commit** `feat(android): the daemon finds the agent's APKs in the install as well as the data directory`

### Task 2: `setup` tải agent khi thiếu

**Files:**
- Modify: `crates/ictl-update/src/lib.rs`, chỉ thêm một dòng `pub use`
- Modify: `apps/iphone-control/src/android_setup.rs` (`apk_report`, `phone`, và test)
- Modify: `apps/iphone-control/src/guide/terminal.rs`: `ask_yes` thành `pub(crate)` nếu cần gọi từ `android_setup`

**Interfaces:**
- Consumes: Task 1: `Config::agent_source`, `ApkSource`.
- Produces:
  - `ictl_update::release_http::{client, download}`: re-export `archive::client` và `archive::download`. Không đổi chữ ký. Tạo `pub mod release_http { pub use crate::archive::{client, download}; }` và nâng hai hàm từ `pub(super)` lên `pub(crate)`.
  - `pub(crate) async fn fetch_agent<F, Fut>(files: &[AgentFile<'_>], get: F) -> anyhow::Result<()> where F: Fn(String) -> Fut, Fut: Future<Output = anyhow::Result<Vec<u8>>>`
  - Hằng số `AGENT_DOWNLOAD_MAX: u64 = 64 << 20`

- [ ] **Step 1: Viết test (thất bại)** trong `android_setup.rs`, với `get` giả trả bytes:
  - `fetch_writes_both_files_after_checking_their_hash`: dùng `AgentFile` có `sha256` đúng của bytes giả. Muốn tiêm hash thì để `AgentFile.sha256` là `&'a str` thay cho `&'static str`, hoặc thêm `agent_files_with`. Kết quả: hai file có đúng nội dung, không còn file `*.part` nào.
  - `a_wrong_hash_leaves_no_file`: bytes sai thì trả `Err`, thông báo chứa hash thật. `server.apk` không tồn tại, thư mục không còn `*.part`.
  - `a_failed_download_leaves_no_file`: `get` trả `Err` thì không có file đích, không có `*.part`.
  - `a_file_that_already_matches_is_not_fetched`: `get` đếm số lần gọi. File đúng có sẵn thì không gọi.
  - `env_paths_are_never_downloaded_over`: với `ApkSource::Env`, hàm `should_offer_download(source, report_empty) -> bool` trả `false`. Với `DataDir`, `Bundled` hay `Missing` mà report không rỗng thì trả `true`.
- [ ] **Step 2:** `cargo test -p iphone-control --locked android_setup` sẽ FAIL.
- [ ] **Step 3: Cài đặt.**
  - `fetch_agent`:
    - tạo thư mục cha;
    - với mỗi file chưa khớp hash, `get(url)` rồi ghi vào `<path>.part` (`File::create`);
    - hash `sha256` khớp thì `rename` sang `path`;
    - không khớp thì xóa `.part` và trả lỗi kèm hash thật.
  - `phone()`: sau khi thấy thiết bị, nếu `should_offer_download` thì hỏi `ask_yes(tr!("下载 Android agent（约 18 MB，来自 GitHub appium/appium-uiautomator2-server）？", "Download the Android agent (about 18 MB, from GitHub appium/appium-uiautomator2-server)?"), true)`.
    - Đồng ý: tải vào `data_agent_apks(&cfg.root)`.
    - `get` thật: `release_http::client()` và `release_http::download(&client, &url, AGENT_DOWNLOAD_MAX, &mut Vec)`.
    - Xong thì in lại `apk_report`.
    - Lỗi thì in lỗi và giữ nguyên báo cáo tải tay.
  - Câu trong `apk_report` "(这一步不会自动下载)" / "(setup doesn't download them)" đổi thành: "（可以让 setup 下载，或手动放好）" / "(setup can download them, or put them there yourself)".
  - Cập nhật test cũ `missing_agent_apks_print_the_path_the_urls_and_the_hashes` cho chữ mới.
- [ ] **Step 4:** test PASS. `cargo clippy` sạch. `cargo test -p ictl-update --all-features --locked` PASS.
- [ ] **Step 5:**
  - Thêm regression case trong `docs/dev/regression-cases.md` (số tiếp theo). Tên test phải có đủ 3 dấu `_` để `tests/check_regression_cases.py` bắt được.
  - Thêm một dòng CHANGELOG (EN và zh-CN) trong mục `[Unreleased]`.
  - Commit `feat(android): setup downloads the agent when no install has it`.

### Task 3: APK trong bản phát hành

**Files:**
- Create: `packaging/android_agent.py`, `packaging/test_android_agent.py`
- Create: `packaging/licenses/appium-uiautomator2-server-LICENSE`, là văn bản LICENSE của repo appium-uiautomator2-server tại tag `v10.6.6`. Nếu repo đó có file NOTICE thì tạo thêm `packaging/licenses/appium-uiautomator2-server-NOTICE` và đóng gói nó cùng chỗ với LICENSE.
- Modify:
  - `.github/workflows/release.yml`: hai bước `Package` (Linux dòng 54–62, macOS dòng 181–189), và trước `cargo deb`
  - `.github/workflows/ci.yml`: job `packages`, dòng 228–262
  - `apps/iphone-control/Cargo.toml` `[package.metadata.deb] assets`
  - `packaging/homebrew/formula.sh` (`def install`)
  - `packaging/installer.py` (`extract`, `bootstrap`, uninstall), `packaging/test_installer.py`
  - `crates/ictl-update/src/archive.rs`: chỉ thêm test
  - `THIRD_PARTY.md`, `docs/licensing.md`
  - `docs/superpowers/specs/2026-12-19-android-support-design.md` mục 5.15: bỏ việc ký lại; ghi APK chính thức được đóng gói nguyên bản, phẳng trong file nén

**Interfaces:**
- Consumes: hằng số trong `agent.rs`; tên file và thư mục ở Global Constraints.
- Produces: `python3 packaging/android_agent.py fetch <dest>` ghi `<dest>/uiautomator2-server.apk`, `<dest>/uiautomator2-server-test.apk`, `<dest>/uiautomator2-server-LICENSE` (và `-NOTICE` nếu có). Sai hash hoặc tải lỗi thì exit khác 0 và không để lại file đích nào.

- [ ] **Step 1: Viết test (thất bại).**
  - `packaging/test_android_agent.py` (unittest, `patch` hàm tải của script):
    - `test_reads_version_and_hashes_from_agent_rs`: đọc ra `10.6.6` và đúng hai hash trong file;
    - `test_fetch_writes_flat_names`;
    - `test_wrong_hash_fails_and_writes_nothing`;
    - `test_urls_are_the_official_release`.
  - `packaging/test_installer.py`:
    - `make_archive` nhận `agent=True` để thêm 3 entry phẳng;
    - `test_install_places_the_android_agent`: sau khi cài có `<prefix>/share/iphone-control/android-agent/{server.apk,test.apk,LICENSE}`, gỡ cài thì thư mục đó mất;
    - `test_archive_without_agent_still_installs`: các bản phát hành cũ không có agent vẫn cài được.
  - `crates/ictl-update/src/archive.rs` `mod tests`: `extract_ignores_flat_agent_files`. File nén có `iphone-control` cùng ba file agent phẳng thì chỉ `candidate` được tạo, không lỗi. Nếu test này FAIL vì code hiện tại, dừng và báo lại; không sửa code cập nhật.
- [ ] **Step 2:** chạy hai file test Python và `cargo test -p ictl-update archive`. Test mới FAIL, trừ `extract_ignores_flat_agent_files` có thể PASS ngay.
- [ ] **Step 3: Cài đặt.**
  - `android_agent.py`:
    - dùng regex đọc `AGENT_VERSION`, `SERVER_APK_SHA256`, `TEST_APK_SHA256` từ `crates/ictl-android/src/agent.rs`;
    - `urllib.request` chỉ với HTTPS;
    - ghi `.part` → kiểm tra sha256 → `os.replace`.
  - `release.yml`:
    - trong cả hai bước `Package`, chạy `python3 packaging/android_agent.py fetch "dist/$name"` trước `tar`;
    - ở job Linux, chạy `python3 packaging/android_agent.py fetch target/android-agent` trước `cargo deb`.
  - Cargo deb assets:
    - `["../../target/android-agent/uiautomator2-server.apk", "usr/share/iphone-control/android-agent/server.apk", "644"]`
    - `["../../target/android-agent/uiautomator2-server-test.apk", "usr/share/iphone-control/android-agent/test.apk", "644"]`
    - `["../../target/android-agent/uiautomator2-server-LICENSE", "usr/share/iphone-control/android-agent/LICENSE", "644"]`
  - `ci.yml` job `packages`:
    - chạy fetch vào `target/android-agent` trước `cargo deb`;
    - sau `apt-get install` thì `test -f /usr/share/iphone-control/android-agent/server.apk && test -f /usr/share/iphone-control/android-agent/test.apk`;
    - chạy `python3 packaging/test_android_agent.py` cùng `test_installer.py`;
    - kiểm tra formula sinh ra có `android-agent` (`grep -F 'pkgshare/"android-agent"' iphone-control.rb`).
  - Formula: `(pkgshare/"android-agent").install "uiautomator2-server.apk" => "server.apk", "uiautomator2-server-test.apk" => "test.apk", "uiautomator2-server-LICENSE" => "LICENSE"`.
  - `installer.py`:
    - `extract` lấy thêm 3 entry đó (và NOTICE nếu có) khi có mặt; vẫn từ chối thư mục con;
    - `bootstrap` ghi chúng vào `<binary.parent.parent>/share/iphone-control/android-agent/` sau khi `os.link` file chạy thành công: từng file một (ghi tên tạm cùng thư mục rồi `os.replace`), xóa file đi kèm mà bản mới không còn mang, không đụng gì khác trong thư mục (với prefix mặc định `~/.local`, đây là `android-agent/` của thư mục dữ liệu, nơi `setup` để `v<version>/`). Chỉ từ chối khi chính thư mục `android-agent` hoặc một file đi kèm là symlink; (sửa ở đợt review cuối: trước đó thay cả thư mục);
    - gỡ cài thì chỉ xóa các file đi kèm, rồi xóa thư mục nếu đã rỗng.
  - `THIRD_PARTY.md` và `docs/licensing.md`: dòng appium-uiautomator2-server ghi "phân phối kèm bản cài (nguyên bản, không ký lại), LICENSE đi kèm".
- [ ] **Step 4:**
  - `python3 packaging/test_android_agent.py`, `python3 packaging/test_installer.py`, `cargo test -p ictl-update --all-features --locked` đều PASS;
  - `shellcheck -s sh packaging/homebrew/formula.sh`;
  - sinh formula như CI làm, rồi `ruby -c`;
  - chạy `python3 packaging/android_agent.py fetch /tmp-dir-trong-scratch` thật **một lần** để chắc URL và hash đúng (dùng mạng, chỉ ở bước kiểm tra này).
- [ ] **Step 5:**
  - Thêm regression case cho Review Focus 1 (file nén phẳng): tên `extract_ignores_flat_agent_files` và `test_install_places_the_android_agent`.
  - Thêm một dòng CHANGELOG.
  - Commit `feat(packaging): releases carry the Android agent's official APKs`.

### Task 4: Báo cáo `doctor` cho Android (hàm thuần)

**Files:**
- Create: `crates/ictl-android-daemon/src/doctor.rs`, `crates/ictl-android-daemon/src/doctor/tests.rs` (theo kiểu `dispatch/tests.rs`)
- Modify: `crates/ictl-android-daemon/src/lib.rs`, chỉ thêm `mod doctor;`

**Interfaces:**
- Consumes: Task 1: `ApkSource`; `ictl_android::oem::OemProfile` (`name`, `verified`, `doctor: Vec<DoctorCheck>` gồm `title_zh/en`, `hint_zh/en`); `ictl_android::adb::EndpointState`; `crate::devices::Found`; `ictl_android::agent::AGENT_VERSION`.
- Produces, dùng ở Task 5:
  - `pub(crate) struct HostFacts { pub adb: Result<Found, String>, pub apks: ApkFacts }`
  - `pub(crate) struct ApkFacts { pub source: ApkSource, pub server: Result<(), String>, pub test: Result<(), String>, pub paths: (PathBuf, PathBuf) }`
  - `pub(crate) struct DeviceFacts { pub label: String, pub emulator_avd: Option<String>, pub oem: &'static OemProfile, pub agent_state: AgentFacts, pub installed_version: Result<Option<String>, String>, pub stay_on: Result<String, String>, pub adb_auth_timeout: Result<String, String>, pub passcode_seen: bool }`
  - `pub(crate) enum AgentFacts { Ready, Starting { last_error: Option<String> } }`
  - `pub(crate) fn report(host: &HostFacts, device: Option<&DeviceFacts>) -> String`

- [ ] **Step 1: Viết test (thất bại)** trong `doctor/tests.rs`. Mỗi test kiểm tra cả `Lang::En` và `Lang::Zh` bằng `with_lang`:
  - `adb_server_down_says_how_to_start_it`: `adb: Err("connection refused")` thì có `❌` kèm lỗi, có `→` nhắc `adb start-server`, và có cách cài (`brew install --cask android-platform-tools` và `apt install adb`). Không có nhóm thiết bị.
  - `no_device_says_to_turn_on_usb_debugging`.
  - `unauthorized_offline_and_no_permissions_each_have_their_hint`: dựng `Found` với `unusable` cho từng trạng thái. `NoPermissions` thì có chữ `udev`.
  - `emulator_shows_its_avd_name`.
  - `apks_missing_say_run_setup`: với `Missing` thì có `❌` và `→ iphone-control setup`. Với `Bundled(dir)` thì có `✅` kèm thư mục.
  - `agent_wrong_version_and_starting_with_error`: `installed_version = Ok(Some("9.0.0"))` thì có `⚠️` kèm `10.6.6`. `Starting { last_error: Some("boom") }` thì có `❌` kèm `boom`.
  - `stay_awake_off_is_a_warning_and_nothing_is_changed`: `stay_on = Ok("0")` thì có `⚠️` và hướng dẫn mở Developer options → Stay awake. Chữ không được nói rằng `doctor` sẽ tự đổi cài đặt.
  - `passcode_seen_mentions_auto_unlock_later`: `ℹ️`.
  - `samsung_profile_lists_its_checks_as_unverified`: dùng `oem::profiles()` lấy profile `samsung`. Báo cáo có tiêu đề hai mục `auto_blocker` và `never_sleeping_apps` theo đúng ngôn ngữ, và có câu "chưa kiểm chứng" (`未在该品牌真机上验证` / `not verified on a device of this maker`). Với `generic` thì không có mục theo hãng.
  - `a_fact_that_could_not_be_read_is_a_warning_for_that_line_only`: `stay_on = Err("timeout")` thì chỉ dòng đó là `⚠️`, các nhóm khác vẫn đủ.
  - `every_line_uses_the_ios_markers`: mọi dòng không rỗng hoặc bắt đầu bằng `== `, hoặc bằng một trong `✅ ⚠️ ❌ ℹ️ `, hoặc là dòng hướng dẫn `     → `.
- [ ] **Step 2:** `cargo test -p ictl-android-daemon --locked doctor::` FAIL.
- [ ] **Step 3: Cài đặt `report`.**
  - Thứ tự nhóm: `== adb`, `== 设备 / Device`, `== Android agent`, `== 设备设置 / Device settings`, `== <hãng> / Maker`.
  - Nhóm hãng chỉ có khi `oem.doctor` không rỗng hoặc `!oem.verified`.
  - Với `adb_auth_timeout`: giá trị `"0"` thì in ✅ "never expires". Giá trị khác thì in ℹ️ kèm hướng dẫn tắt bằng "Disable adb authorization timeout".
  - Chữ tiếng Trung viết theo giọng của `ictl-daemon/src/doctor.rs`.
- [ ] **Step 4:** test PASS, clippy sạch.
- [ ] **Step 5:** commit `feat(android): doctor's report for an Android device`.

### Task 5: `doctor` chạy thật trên daemon Android và CLI

**Files:**
- Modify:
  - `crates/ictl-android-daemon/src/doctor.rs`: thêm phần thu thập
  - `crates/ictl-android-daemon/src/dispatch.rs`: bỏ `Request::Doctor` khỏi nhánh từ chối ở dòng 415, và định tuyến nó
  - `crates/ictl-android-daemon/src/dispatch/check.rs`: bỏ `Request::Doctor` khỏi danh sách chỉ dành cho iOS ở dòng 28
  - `crates/ictl-android-daemon/src/fake_adb.rs`: trả lời `host:version` và lệnh shell theo kịch bản
  - `apps/iphone-control/src/main.rs`: bỏ `Command::Doctor` khỏi `ios_only_name` ở dòng 489, cập nhật doc comment, và sửa test ở các dòng ~960 và ~1116 đang coi `doctor` là lệnh bị từ chối trên Android
- Test: `crates/ictl-android-daemon/src/dispatch/tests.rs` (hoặc `doctor/tests.rs`)

**Interfaces:**
- Consumes: Task 4 (`HostFacts`, `DeviceFacts`, `AgentFacts`, `report`), Task 1 (`Config::agent_source`, `agent_apks`).
- Produces:
  - `impl Daemon { pub(crate) async fn doctor_host(&self) -> HostFacts; pub(crate) async fn doctor_device(&self, g: &mut Inner) -> Option<DeviceFacts> }`
  - `FakeEndpoint::shell(self, cmd: &str, stdout: &str) -> Self`: một lệnh shell có kết quả cố định, exit 0
  - `FakeAdb` trả lời `host:version` bằng `0029`

- [ ] **Step 1: Viết test (thất bại).**
  - `doctor_answers_with_no_device`: dùng `FakeAdb::start(vec![])`. `Request::Doctor` trả về `Response` dạng text, có nhóm adb ✅ và câu "không có thiết bị".
  - `doctor_answers_when_adb_hangs`: dùng `FakeAdb::silent()`. Phải trả lời trong vòng 12 s (`tokio::time::timeout`), có ❌ ở nhóm adb.
  - `doctor_reads_the_device_without_changing_it`:
    - thiết bị có kịch bản `settings get global stay_on_while_plugged_in` → `0`, `settings get global adb_allowed_connection_time` → `0`, `dumpsys package io.appium.uiautomator2.server` → `versionName=10.6.6`;
    - báo cáo có `10.6.6` và Stay awake ⚠️;
    - danh sách lệnh shell fake đã nhận không có lệnh nào chứa `put`, `locksettings` hay `svc`;
    - không có lệnh nào ngoài kịch bản, `getprop` và các lệnh agent đã biết.
  - `doctor_is_not_refused_on_android` (CLI, `main.rs`): `ios_only_name(Some(&Command::Doctor))` là `None`.
- [ ] **Step 2:** các test đó FAIL.
- [ ] **Step 3: Cài đặt.**
  - `doctor_host`:
    - gọi `crate::devices::discover` với `PropsCache` mới;
    - mỗi lệnh adb được giới hạn thời gian: dùng `discover_within` với khoảng 5 s;
    - với APK thì gọi `verify_apk` trên `cfg.agent_apks`, nguồn lấy từ `cfg.agent_source`.
  - `doctor_device`:
    - chỉ chạy khi có `g.current`;
    - mỗi lệnh shell có timeout khoảng 3 s, lỗi thành `Err` của mục đó;
    - `installed_version` qua `ictl_android::agent::installed_version`;
    - `AgentFacts` lấy từ `g.state` (`Ready`, hoặc `WdaStarting { last_error }`);
    - `passcode_seen = g.unlock.passcode_at.is_some()`;
    - `emulator_avd` lấy từ `DeviceId::Emulator`;
    - `oem` lấy từ `ictl_android::oem::detect(&current.props)`.
  - Định tuyến: phần máy chủ chạy **trước** khi giữ khóa thiết bị, như iOS `doctor_host`. Sau đó vào đường khóa cùng chế độ admission với `Request::Status`, rồi gọi `report`.
  - Không thêm `Request::Doctor` vào `checks_endpoint`, vì nó không gắn với kết nối nào.
- [ ] **Step 4:**
  - `cargo test -p ictl-android-daemon --all-features --locked` PASS;
  - `cargo test -p iphone-control --all-features --locked` PASS;
  - `git diff --quiet main -- <đường dẫn iOS>` sạch.
- [ ] **Step 5:**
  - Thêm regression case cho Review Focus 3 (`doctor_answers_when_adb_hangs`) và cho tính chỉ đọc (`doctor_reads_the_device_without_changing_it`).
  - Thêm một dòng CHANGELOG.
  - Website: thêm `doctor` cho Android vào `website/en/guide/` và `website/guide/`, ở trang đang nói về Android. Dùng `grep -rl "Android" website/en/guide website/guide` để tìm.
  - Commit `feat(android): iphone-control doctor on an Android instance`.

### Task 6: Kiểm chứng (controller)

- [ ] Chạy toàn bộ gate (lệnh như PR #11):
  - fmt, cả hai lần clippy, `cargo test --workspace --all-features --locked`, `cargo doc`;
  - `check_regression_cases.py`, `tests/device` unittest;
  - `node --test tests/viewer/`, smoke Chrome;
  - `packaging/test_installer.py`, `packaging/test_android_agent.py`;
  - kiểm tra đường dẫn iOS không đổi.
- [ ] Tải thật: `iphone-control setup` (bản debug của nhánh) trên emulator, với `--data-dir` là một thư mục tạm trong scratch. Kết quả mong đợi:
  - hỏi tải, tải xong khớp hash;
  - chạy lần hai thì không hỏi nữa.
- [ ] Mô phỏng bản cài:
  - chạy `python3 packaging/android_agent.py fetch <tmp>/bin`, chép bản debug vào `<tmp>/bin/iphone-control`;
  - daemon chạy từ đó tìm thấy `Bundled`, kiểm tra trong log hoặc trong `doctor`.
- [ ] `doctor` trên emulator, dùng daemon của nhánh ghim vào `emulator:<avd>`:
  - khi agent đang chạy;
  - khi agent đã dừng (`am force-stop io.appium.uiautomator2.server`; không dùng `am kill-all`).
- [ ] `doctor` trên Pixel: **phải hỏi người dùng trước**. Không gõ gì lên máy, không đổi cài đặt.
- [ ] `doctor` của iOS: output của bản nhánh và của main giống hệt nhau. Có thể kiểm bằng test hiện có của `ictl-daemon`, vì crate đó không đổi.
- [ ] Trả lại trạng thái máy:
  - dừng agent mà mình đã khởi động;
  - dừng daemon và viewer của mình theo PID;
  - xóa thư mục tạm.
