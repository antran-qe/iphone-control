# Thông báo: Slack cho iOS và Android, và thông báo của daemon Android

Ngày: 2026-12-24. Nền: main 730a754 (sau 4b, PR #13). Spec gốc: `docs/superpowers/specs/2026-12-19-android-support-design.md` (mục tiêu "chạy không người trông … có thông báo").

## Ý định

Người dùng chạy QA Android (và iOS) không người trông. Khi máy cần người can thiệp, họ muốn được báo vào một kênh Slack. Hôm nay daemon iOS báo qua Bark và Telegram; daemon Android không báo gì, và bước Notify của `setup` trên Android chỉ in "chưa hỗ trợ, bỏ qua".

Thành công: một kênh Slack nhận tin khi Pixel/máy ảo mất kết nối, tự mở khoá bị tắt, adb mất quyền, agent không lên được, daemon khởi động lại bất thường, hoặc tác vụ AI chờ xác nhận; iPhone cũng gửi được tất cả các thông báo hiện có qua Slack.

## Mục tiêu

1. Kênh **Slack Incoming Webhook**, dùng được cho cả iOS và Android, cạnh Bark và Telegram.
2. Daemon Android gửi 6 nhóm sự kiện (người dùng chốt; thêm sau khi có nhu cầu):
   1. Máy đang test mất kết nối quá `OFFLINE_ALERT_MIN` phút (mặc định 10), kể cả khi daemon đã tự chuyển sang máy khác — khi đó thông báo nói rõ agent đang dùng máy nào; báo khi chính máy đó có lại.
   2. Tự mở khoá bị tắt (đường của 4b).
   3. adb mất quyền: cần bấm "Allow" trên máy.
   4. Agent không lên được sau nhiều lần thử (và báo khi agent lên lại — quyết định của mình, xem dưới).
   5. Daemon khởi động lại bất thường.
   6. Tác vụ AI chờ người xác nhận quá lâu.
3. `setup` trên Android có bước Notify như iOS (có Slack); `notify-test` trên Android gửi mẫu của các sự kiện Android.

## Không làm

- Không thêm sự kiện ngoài danh sách trên (app crash, pin yếu… để sau).
- Không đổi danh sách sự kiện, câu chữ, thời gian chống trùng của iOS.
- Không có watchdog phát hiện daemon Android bị treo (chỉ phát hiện lần chạy trước tắt không sạch).
- Không gửi nội dung xác nhận của tác vụ AI (iOS cũng chỉ gửi tiêu đề và việc cần làm).
- Không dùng Slack bot token / API `chat.postMessage`; chỉ Incoming Webhook.

## Không được xảy ra (anti-goals)

- URL webhook (có mã bí mật) lọt vào log, `Debug`, thông báo lỗi, `status`, `doctor` hay repo.
- Gửi thông báo làm chậm hoặc chặn daemon (gửi phải chạy nền như iOS).
- Hành vi iOS đổi ngoài việc thêm Slack.
- Spam: cùng một sự kiện báo lặp lại liên tục.

## Ràng buộc

- Repo public: không serial, UDID, tên máy thật, URL webhook thật, email trong fixture/docs/log/PR. Placeholder: `0A1B2C3D4E5F`, `emulator:ictl-ci`, `https://hooks.slack.com/services/T000/B000/XXXX`.
- Tên biến môi trường đi qua `ictl_protocol::env` (test đã chặn chuỗi `"ICTL_…"`/tên biến viết tay trong code không phải test).
- Đổi `crates/ictl-daemon` là đổi đường iOS: PR cần nhãn `ios-change`, và phải chạy hồi quy trên iPhone thật trước khi merge.
- Cổng kiểm tra như các phase trước (fmt, clippy có/không `--all-features`, test cả workspace, rustdoc `-D warnings`, `tests/check_regression_cases.py`).

## Các cách đã cân nhắc

- **A. Crate dùng chung `ictl-notify` (người dùng chọn).** Cấu hình kênh, hàm gửi (Bark, Telegram, Slack) và bộ chống trùng theo khoá nằm ở crate mới. iOS giữ enum sự kiện và câu chữ, gọi hàm gửi chung. Android có enum sự kiện riêng. Cái giá: diff iOS ở `notify.rs`, `config.rs` (chủ yếu chuyển code), cần `ios-change` và hồi quy iPhone.
- **B. Mỗi bên tự viết phần gửi.** Diff iOS nhỏ hơn nhưng hai bản code xử lý token/webhook, dễ lệch nhau. Bỏ.
- **C. Daemon Android phụ thuộc `ictl-daemon`.** Kéo theo WDA, ký app…, phá ranh giới iOS/Android. Bỏ.

## Thiết kế

### 1. Crate `crates/ictl-notify`

- `NotifyConfig` chuyển từ `ictl-daemon/src/config.rs` sang đây, thêm trường `slack_webhook: Option<String>`. `Debug` vẫn chỉ in `<set>/<unset>` cho mọi trường bí mật (kể cả Slack). `any()` tính cả Slack; thêm `channels() -> usize` để `notify-test` (hôm nay tự đếm ở `status.rs`) dùng chung. `ictl-daemon` re-export (`pub use ictl_notify::NotifyConfig`) để chỗ gọi cũ (`ictl_daemon::config::NotifyConfig`) không phải đổi.
- `NotifyConfig::from_env(get)` đọc `TG_BOT_TOKEN`, `TG_CHAT_ID`, `BARK_SERVER`, `BARK_KEY`, `SLACK_WEBHOOK_URL` qua một hàm đọc biến được truyền vào (iOS và Android đều đã có cách đọc env riêng; Android còn đọc file env của instance).
- `pub async fn send(cfg, group, title, body) -> usize`: chuyển từ `ictl-daemon/src/notify.rs` (Telegram, Bark: giữ hành vi, timeout 20 s, lỗi chỉ ghi log với `without_url()`). `group` là nhóm Bark (iOS truyền `"iPhone"` như hôm nay, Android truyền `"Android"`). Thêm Slack:
  - `POST <webhook>` JSON `{"text": "*<title>*\n<body>"}`; escape `&`, `<`, `>` theo quy tắc Slack.
  - Lỗi ghi log không kèm URL (reqwest `without_url()`); không bao giờ in URL.
  - Thành công khi HTTP 2xx.
- `pub struct Dedup` theo khoá: `should_send(key: &'static str, cooldown: Option<Duration>, now) -> bool`, `clear(key)`, `was_sent(key)` — đúng ngữ nghĩa hiện tại của iOS (`None` = chờ sự kiện hồi phục xoá; `Some(0)` = luôn gửi; `Some(d)` = cách nhau ít nhất `d`).
- iOS: `ictl-daemon/src/notify.rs` giữ `Event`, `Target`, `title_body`, `cooldown`, `samples`; `Dedup` của iOS thành lớp mỏng gọi `ictl_notify::Dedup` với `e.key()` và `cooldown(e)`; `notify::send` re-export hoặc gọi `ictl_notify::send`. Các test hiện có của iOS phải còn nguyên và vẫn chạy.

### 2. Biến môi trường

- Thêm `SLACK_WEBHOOK_URL` vào `ictl_protocol::env` (`Kind::Notify`, `in_settings_file` như `TG_BOT_TOKEN`), vào trang cấu hình (en/zh). `ictl_protocol::env` không có cờ "bí mật": tính bí mật đến từ `Debug` của `NotifyConfig` và từ việc không bao giờ in giá trị.
- Lưu trong `~/.config/iphone-control/env` như các key khác (iOS và Android trên cùng máy dùng chung kênh).

### 3. Sự kiện Android (`crates/ictl-android-daemon/src/notify.rs`)

Enum riêng, câu chữ zh/en theo giọng của iOS. `Target`: tên máy như daemon Android biết (model, ví dụ "Pixel 8a"; máy ảo dùng tên AVD); không có thông tin thì "Android". Không đưa serial vào thông báo.

| Sự kiện | Khi nào | Chống trùng | Ghi chú |
|---|---|---|---|
| `DeviceOffline { minutes, now_using }` | **Máy đang test** — máy daemon điều khiển gần nhất (ghim, chọn, hay tự động) — không còn dùng được liên tục `offline_alert` (đã có trong `Config`, mặc định 10 phút; 0 = tắt), **kể cả khi daemon đã tự chuyển sang máy khác** (người dùng chọn cách (2)). Daemon khởi động mà chưa từng có máy nào quá `offline_alert`: cũng báo, với tên "không có máy" | đến khi `DeviceOnline` | daemon ghi nhớ id + tên của máy đang test khi nó biến mất (trạng thái mới, sống qua `let_go`). `now_using`: nếu daemon đã chuyển sang máy khác thì thông báo nói rõ (người dùng yêu cầu), ví dụ "Pixel 8a đã mất kết nối 10 phút. Từ 14:05 agent đang điều khiển máy khác: Pixel_9a-automation." Không chuyển được thì nói daemon đang chờ máy quay lại |
| `DeviceOnline { minutes }` | Chính máy đang test đó dùng được lại (máy khác vào không tính), chỉ khi `DeviceOffline` đã được gửi. Nếu daemon đang điều khiển máy khác, thông báo nói máy đã quay lại và daemon vẫn điều khiển máy kia theo quy tắc chọn máy hiện có (không tự chuyển về) | luôn gửi | xoá khoá offline và quên máy đang test cũ khi daemon điều khiển lại nó, hoặc khi người dùng `select` máy khác |
| `UnlockDisabled` | Trong `unlock.rs` sau khi nhập PIN: kết quả `Wrong`, hoặc `Unsure` khi bản ghi tắt còn đó (không phát ở chỗ `pin.rs` ghi bản ghi trước số thứ 2 — bản ghi đó bị xoá khi mở khoá thành công) | luôn gửi (mỗi máy chỉ tắt một lần tới `unlock-reset`) | câu chữ Android: mở khoá bằng tay, kiểm lại PIN (`passcode set`), rồi `unlock-reset` |
| `NeedsTrust` | Trạng thái daemon là `DeviceState::NeedsTrust` (không có máy dùng được và có endpoint `unauthorized`/`no permissions`). Một máy khác bị `unauthorized` trong khi daemon vẫn đang điều khiển một máy dùng được thì không báo | đến khi trạng thái hết `NeedsTrust` | "Bấm Allow trên máy; nên bật 'Disable adb authorization timeout'" |
| `AgentDown` | **3 lần khởi động agent liên tiếp** không đưa agent tới trạng thái sẵn sàng trên cùng một máy: tính cả lỗi khởi động, agent "zombie" không qua kiểm tra sức khoẻ, và agent mất rồi khởi động lại; không tính lần không lấy được maintenance lease. Bộ đếm về 0 khi agent sẵn sàng hoặc khi đổi sang máy khác | đến khi `AgentBack` | quyết định của mình: với backoff 60/120 s là khoảng 3–4 phút; kèm lý do lỗi cuối (đã có sẵn, không chứa bí mật), cắt ngắn. Bộ đếm nằm ngoài `AgentMachine` để không bị `reset()` xoá khi kết nối lại cùng máy |
| `AgentBack` | Agent sẵn sàng lại, chỉ khi `AgentDown` đã gửi | luôn gửi | quyết định của mình, đối xứng `WdaRecovered` của iOS |
| `DaemonRestarted { recent, suppressed }` | Lúc khởi động thấy dấu "đang chạy" của lần trước còn đó (tắt không sạch) | 30 phút, lưu xuống đĩa để không bão khi crash lặp | dấu là một file trong `data_dir` của instance, ghi lúc start, xoá khi tắt sạch; đếm số lần trong 1 giờ như iOS |
| `TaskWaiting { title, action }` | `ictl_tasks::Tasks::unanswered` (như iOS `tell_unanswered`) | luôn gửi | chỉ tiêu đề và việc cần làm, cắt 80 ký tự |

- Gửi qua một `Daemon::notify(&self, g, e)` giống iOS: kiểm `Dedup`, dựng tiêu đề/nội dung theo ngôn ngữ của daemon, ghi một dòng `tracing` "Notification: <title>" (daemon Android không có event log như iOS; không thêm), rồi gửi nền (không giữ khoá `Inner` khi gửi; khi tắt daemon cho tối đa ~2 s để gửi xong như iOS).
- Không có kênh nào được cấu hình: vẫn ghi dòng log sự kiện, không gửi.

### 4. CLI

- `setup` (cả iOS và Android): bước Notify thêm lựa chọn **Slack**.
  - Hỏi URL webhook bằng ô nhập ẩn; chỉ nhận URL bắt đầu bằng `https://hooks.slack.com/`; sai thì báo và hỏi lại hoặc bỏ.
  - Giữ mô hình hiện tại: chọn một kênh thì xoá các kênh khác khỏi file env (người dùng vẫn có thể tự điền nhiều kênh bằng tay; daemon gửi tới mọi kênh đã điền).
  - Đổi kênh thì khởi động lại daemon và gửi một tin thử, như iOS hôm nay.
  - Android: bỏ câu "chưa hỗ trợ"; `notify_intro(Android)` nói thông báo dùng cho những việc gì (6 nhóm ở trên). Bước Notify có lại trong danh sách bước và mục `--reconfigure` của Android.
- `notify-test [event]`: theo nền tảng của máy (`cli_platform()`); Android gửi mẫu của các sự kiện Android (mỗi loại một tin, tiêu đề bắt đầu bằng "[test]"), tên máy lấy từ daemon Android nếu đang chạy. Thông báo "chưa cấu hình kênh" nhắc cả `SLACK_WEBHOOK_URL`.
- `status`: dòng "Notify" hôm nay đã in cho Android nhưng luôn sai ("chưa cấu hình") vì snapshot Android không điền `notify_configured`: sửa để snapshot Android điền đúng. Không in giá trị bí mật.

### 5. Tài liệu

`notifications.md` (en/zh): Slack (cách tạo Incoming Webhook, ví dụ placeholder), phần Android với 6 nhóm sự kiện. `configuration.md` (biến mới), `cli.md` (`notify-test` trên Android), `SECURITY.md`/`security.md` (URL webhook là bí mật), hai CHANGELOG, các dòng mới trong `docs/dev/regression-cases.md`.

### 6. Kiểm thử

- Unit: escape Slack; `Debug` không lộ URL; `send` tới server giả (Slack 2xx/4xx, không in URL khi lỗi); `Dedup` theo khoá; từng sự kiện Android được phát ở đúng chỗ (fake adb/thiết bị giả: offline quá ngưỡng, online lại, unauthorized, 3 lần start lỗi rồi lên lại, dấu chạy dở lúc khởi động, câu hỏi chưa trả lời); câu chữ zh/en; test iOS hiện có còn nguyên.
- Máy ảo / Pixel (với sự đồng ý của người dùng): `notify-test` tới một kênh Slack thật do người dùng tự cấu hình (người dùng tự nhập URL); thử thật offline (rút cáp/tắt adb của máy ảo không được — dùng ngưỡng nhỏ và một máy người dùng cho phép), agent bị `am force-stop` lặp.
- iPhone thật: hồi quy mặc định (`tests/device/run.py`), `notify-test` qua Slack, cùng các kênh cũ còn chạy.

## Để lại cho người làm

- Cấu trúc module trong `ictl-notify`, tên hàm phụ, cách truyền hàm đọc env.
- Cách nối từng sự kiện vào vòng `supervise`/`devices` hiện có của Android, miễn đúng bảng trên.
- Câu chữ chính xác của các thông báo Android (theo giọng iOS, có zh và en).
- Tên file dấu "đang chạy" và định dạng của nó.
