# 4c: điều khiển Android qua Wi-Fi bằng `adb tcpip`

Ngày: 2026-12-25. Nền: main 6cebfe3 (sau PR #14). Spec gốc: `docs/superpowers/specs/2026-12-19-android-support-design.md` mục 5.12 (Wi-Fi), 5.17 (bảo mật), 7 (tiêu chí "Handoff USB → Wi-Fi").

## Ý định

Người dùng chạy QA Android không người trông. Họ muốn hai việc (lời người dùng: "rút cáp vẫn chạy được và có thể nhiều session, mỗi session đang test trên một device khác nhau"):

1. **Rút cáp vẫn chạy tiếp.** Một session đang điều khiển máy qua USB; rút cáp thì session chạy tiếp, tool đang chạy không lỗi, không gửi lặp thao tác, gián đoạn tối đa vài giây.
2. **Nhiều session, mỗi session một máy, có thể không cáp.** Mỗi máy có instance daemon riêng (phase 3b: `instance add --platform android`, lease). Với 4c các máy đó chạy qua Wi-Fi, nên không còn bị giới hạn bởi số cổng USB.

Hôm nay `iphone-control wifi` trên Android bị từ chối ("chỉ dùng cho iPhone/iPad"), và daemon Android từ chối `Request::Wifi`/`WifiList`. Daemon đã biết gom các kết nối USB và mạng của cùng một máy theo device id (`ro.serialno`), nhưng chưa tự bật hay nối lại Wi-Fi, và mỗi khi kết nối đổi (kể cả khi cắm cáp lại) thì khởi động lại agent.

## Mục tiêu

1. `iphone-control wifi on|off|list` dùng được trên Android, cùng lệnh và cùng `Request` như iOS.
2. `wifi on` (máy đang cắm USB): bật `adb tcpip`, đọc IP Wi-Fi của máy, `adb connect`, ghi nhớ. Từ đó rút cáp không làm gián đoạn agent.
3. Daemon tự nối lại địa chỉ đã nhớ (daemon khởi động lại, Wi-Fi chập chờn), và khi máy được cắm USB lại sau khi khởi động lại hay đổi IP thì tự bật lại Wi-Fi.
4. Nhiều instance, mỗi instance một máy qua Wi-Fi, không instance nào nhận nhầm máy của instance khác.
5. Nhắc bảo mật khi bật `tcpip`.

## Không làm trong 4c

- **Wireless debugging có pairing** (Android 11+, TLS, tìm lại máy qua mDNS khi đổi IP, không cần cáp). Người dùng ghi nhận là cải tiến sau, PR riêng.
- Không cho chọn cổng: luôn 5555.
- Không có agent chạy tách khỏi adb (cách B, đã loại: chưa kiểm chứng, spike thấy agent thành "xác sống" khi shell của nó chết).
- Không thêm tool MCP mới; Wi-Fi chỉ qua CLI như iOS.
- Không đổi hành vi iOS.

## Không được xảy ra

- Instance tự nhận một máy chỉ xuất hiện qua mạng mà không ai bật Wi-Fi cho nó ở máy tính này.
- Cắm cáp lại làm agent đang chạy tốt bị khởi động lại.
- Một thao tác (tap, gõ) bị gửi hai lần vì handoff.
- `wifi on` mở cổng 5555 mà không nói cho người dùng.
- IP LAN, serial, tên máy thật lọt vào repo (fixture, docs, test). Placeholder: `192.0.2.10:5555`, `0A1B2C3D4E5F`, `emulator:ictl-ci`.

## Giới hạn người dùng đã chấp nhận

`adb tcpip` mất khi máy khởi động lại; máy đổi IP thì địa chỉ đã nhớ không còn đúng (tcpip không quảng bá qua mDNS). Khi đó phải cắm USB một lần. Daemon báo qua kênh thông báo (#14) và tự bật lại khi cáp được cắm (mục 6).

## Ràng buộc

- Rust 2024, tokio; client adb nói thẳng giao thức adb server (`crates/ictl-android/src/adb`), không gọi binary `adb`.
- Crate iOS (ictl-daemon, ictl-device, …) không bị đụng tới, nên không cần nhãn `ios-change` hay chạy regression iPhone. Nếu phải đụng `ictl-protocol` thì chỉ thêm, không đổi.
- Tiêu chí spec mục 7: "Handoff USB → Wi-Fi: agent sống sót, hoặc tự khởi động lại trong ≤ 10 s mà không gửi lại input".
- Trên thiết bị: không `settings put`, không đổi Wi-Fi, tài khoản, developer options. `tcpip:`/`usb:` của adbd được phép vì đó chính là tính năng.
- CI emulator không kiểm được tcpip (IP 10.0.2.15 của emulator không tới được từ host); kiểm bằng fake adb trong test và bằng Pixel thật (có sự đồng ý của người dùng).

## Các cách đã cân nhắc

| | Cách | Được | Mất |
|---|---|---|---|
| **A (chọn)** | Agent chạy theo đường Wi-Fi: sau `tcpip` khởi động lại agent qua kết nối Wi-Fi; daemon bám kết nối agent đang chạy | Đã kiểm chứng bằng spike (khởi động lại qua Wi-Fi 1,43–1,64 s; tap chạy sau khi rút cáp, +51 ms). Đường USB không đổi. Biết agent chết ngay (shell kết thúc) | Wi-Fi rớt khi cáp vẫn cắm thì agent chết, khởi động lại qua USB ~2–3 s (vẫn ≤ 10 s) |
| B | Agent tách khỏi adb (`am instrument` không `-w`, chạy nền) | Rớt cáp hay Wi-Fi đều không cần khởi động lại | Chưa kiểm chứng (có thể thành xác sống); mất tín hiệu agent chết ngay và lý do chết (phải chờ kiểm tra ~30 s); đổi cách khởi động cho mọi máy Android |

Người dùng chọn A.

## Thiết kế

### 1. Bản ghi "máy đã bật Wi-Fi"

- Mỗi máy một file trong thư mục dùng chung của mọi instance, cạnh lease: `<root>/android-devices/wifi/<lease_file_name(id)>.json` (`identity::lease_file_name`). Nội dung: device id, địa chỉ `ip:5555`, thời điểm bật. Ghi kiểu atomic (file tạm + rename).
- Dùng chung vì adb server dùng chung: một `adb connect` của instance này hiện ra ở mọi instance. Mỗi máy một file để hai instance không ghi đè lẫn nhau.
- Chỉ máy thật (`DeviceId::Real`). Emulator: `wifi on` từ chối với lời giải thích.

### 2. Kết nối mạng nào được dùng

Một endpoint mạng của máy thật (`ip:port`, không có `usb:`) chỉ được dùng khi máy đó có bản ghi Wi-Fi **và** địa chỉ khớp bản ghi. Endpoint mạng khác bị bỏ qua: không được chọn, không tính vào `links`, và `devices` ghi chú là "kết nối Wi-Fi chưa bật bằng `wifi on`, bỏ qua".

Hệ quả có chủ ý (quyết định của mình): ai đang dùng `adb connect <ip>:5555` bằng tay sẽ thấy daemon bỏ qua kết nối đó sau khi nâng cấp; chạy `iphone-control wifi on` một lần (có cáp) là xong. CHANGELOG và ghi chú trong `devices` nói rõ điều này.

Tự nối lại tới một địa chỉ đã nhớ mà serial ở đó không khớp (máy khác đang dùng IP đó): ngắt ngay, ngừng tự nối lại tới địa chỉ đó cho tới lần cắm USB sau (mục 6), ghi một dòng log; không để máy khác liên tục hiện hộp thoại RSA.

Ngoại lệ: endpoint wireless debugging đã pair (`._adb-tls-connect._tcp`) vẫn được dùng như hôm nay, vì pairing là thao tác có chủ ý trên máy (quyết định của mình, để không làm hỏng ai đang dùng pairing tay; pairing chính thức để PR sau).

### 3. `wifi on [device]`

1. Chọn máy giống iOS (`ictl-daemon/src/wifi.rs` `wifi_target`): theo tên hoặc id nếu có; không có thì máy đang điều khiển; không có nữa thì máy USB duy nhất; còn lại thì báo "chỉ rõ máy".
2. Phạm vi và lease giống iOS: instance được ghim chỉ đổi máy của mình; phải giữ lease của máy (hoặc giành được) trong suốt lệnh; máy instance khác đang giữ thì từ chối và nói ai giữ.
3. Máy phải đang cắm USB và ở trạng thái `device` (đã cho phép RSA).
4. Đọc IPv4 của Wi-Fi qua USB (`ip -f inet addr show wlan0`, đọc `inet A.B.C.D/`). Không có thì từ chối: "máy chưa vào Wi-Fi".
5. Đã ở tcpip 5555 (`getprop service.adb.tcp.port` = 5555) thì bỏ qua bước này. Chưa thì mở service `tcpip:5555` trên kết nối USB. adbd khởi động lại: kết nối USB mất rồi quay lại sau khoảng 1–3 giây, và agent đang chạy qua USB chết.
6. `host:connect:<ip>:5555`, chờ endpoint đó lên `device`. Đọc `ro.serialno` qua endpoint mới, phải trùng device id; không trùng thì ngắt kết nối và báo lỗi (một máy khác ở IP đó).
7. Ghi bản ghi (mục 1).
8. Máy này đang được instance điều khiển: khởi động lại agent ngay trên kết nối Wi-Fi (mục 4), không chờ vòng kiểm tra.
9. Kết quả (en/zh như mọi câu khác) gồm:
   - "Đã bật Wi-Fi cho <máy> (<ip>:5555). Có thể rút cáp."
   - Nhắc bảo mật: "`adb tcpip` mở cổng 5555 trên mạng LAN, không mã hoá (vẫn cần khoá RSA đã được cho phép). Chỉ dùng trong mạng tin cậy; tắt bằng `iphone-control wifi off`."
   - Giới hạn: "Máy khởi động lại hoặc đổi mạng thì cắm USB một lần, daemon sẽ tự bật lại."

### 4. Agent: chạy ở đâu, lưu lượng đi đường nào

Hai thứ tách nhau:
- **Kết nối giữ agent:** kết nối mà shell `am instrument -w` của agent chạy trên đó. Kết nối này mất thì agent chết.
- **Kết nối cho lưu lượng:** mỗi yêu cầu HTTP tới agent (`tcp:6790`), MJPEG (`tcp:7810`) và lệnh shell (screencap, input…) mở một stream adb mới theo `AdbTarget`. Đổi đường không ảnh hưởng agent.

Quy tắc:
- Máy có bản ghi Wi-Fi và endpoint Wi-Fi đang `device`: agent khởi động trên **Wi-Fi**. Máy không có thì trên USB như hôm nay.
- **Thao tác** (mọi thứ làm thay đổi máy: tap, vuốt, gõ, phím, mở app, lệnh shell có tác dụng) luôn đi qua **kết nối giữ agent**. Rút cáp giữa một thao tác không làm mất nó, và không bao giờ phải gửi lại.
- **Đọc** (ảnh chụp, cây giao diện, `/status`, MJPEG) đi qua **USB khi đang cắm**, không thì qua kết nối giữ agent. Một lần đọc bị đứt vì rút cáp được thử lại **một lần** qua kết nối giữ agent; đọc không có tác dụng phụ nên thử lại an toàn (ngoại lệ có chủ ý cho quy tắc "không thử lại" của `u2.rs`/`http.rs`, chỉ cho đọc). MJPEG đang phát thì nối lại qua đường còn lại.
- Như vậy rút cáp không làm tool đang chạy báo lỗi, và không thao tác nào bị gửi hai lần. Giá phải trả: khi đã bật Wi-Fi, thao tác chậm hơn qua USB khoảng 50 ms (spike: +51 ms). Lý do (quyết định của mình): ảnh chụp và MJPEG là phần nặng, đi USB khi có cáp.
- Cắm hay rút cáp chỉ đổi đường đọc, không khởi động lại agent và không huỷ yêu cầu đang chờ.
- Kết nối giữ agent mất mà máy vẫn còn đường khác: khởi động lại agent trên đường còn lại ngay (daemon biết qua shell kết thúc). Trường hợp chính: Wi-Fi rớt khi cáp còn cắm, agent lên lại qua USB. Agent không tự chuyển về Wi-Fi khi Wi-Fi có lại; lần chuyển sau xảy ra khi nó chết hoặc `wifi on` chạy lại.
- Thứ tự "cáp trước" trong `core.rs` (so `serial`/`transport_id` của `endpoints[0]`, đổi là reset agent) được thay bằng quy tắc trên: agent chỉ reset khi **kết nối giữ agent** biến mất hoặc máy đổi.
- `DaemonSnapshot.endpoint_id` / `expect_endpoint` theo kết nối giữ agent, không theo đường lưu lượng. Như vậy rút cáp không làm yêu cầu đang chờ bị từ chối vì "kết nối đã đổi".
- `link` trong snapshot là đường lưu lượng hiện tại (usb/wifi), để viewer và `status` hiện đúng.

### 5. Tự nối lại

- Mỗi vòng supervise, với mỗi bản ghi Wi-Fi mà instance này **được phép giữ máy** (được ghim vào máy đó; hoặc không ai khác giữ lease và instance không bị giới hạn bởi restricted mode, đúng như `pick` hôm nay), nếu adb không có endpoint cho địa chỉ đó: `host:connect` tới địa chỉ đó.
- Chạy ngoài khoá thiết bị, có thời hạn (`ADB_TIMEOUT`) và giãn dần khi không được (10 s, 20 s, 40 s, tối đa 60 s; reset khi nối được). Không ghi log mỗi lần thất bại, chỉ lần đầu và lần nối lại được.
- Hai instance cùng `connect` một địa chỉ thì vô hại (adb trả "already connected").

### 6. Tự bật lại khi cắm USB

Máy có bản ghi Wi-Fi xuất hiện qua USB mà không có endpoint Wi-Fi, và lần `connect` gần nhất tới địa chỉ đã nhớ thất bại. Instance giữ máy đó (lease) xử lý.

Khi nào (quyết định của mình, vì bật lại sẽ khởi động lại adbd và làm agent đang chạy qua USB chết):
- Làm **một lần khi máy vừa xuất hiện qua USB, trước lần khởi động agent đầu tiên** trên kết nối đó.
- Nếu lúc đó máy chưa vào Wi-Fi: không làm gì. Các vòng sau chỉ thử lại khi **không có tác vụ AI nào đang mở** (`ictl-tasks`). Session dùng tool trực tiếp (MCP, CLI) có thể thấy một lần agent khởi động lại ≤ 10 s, không gửi lại thao tác (đúng tiêu chí spec).

Các bước:
- Đọc IP Wi-Fi hiện tại và `service.adb.tcp.port` qua USB.
- Cổng không phải 5555 (máy đã khởi động lại): mở `tcpip:5555`, như bước 5 của `wifi on`.
- IP khác bản ghi (đổi mạng): cập nhật bản ghi.
- Rồi `connect` và kiểm tra serial như `wifi on`. Agent sẽ khởi động lại trên Wi-Fi (mục 4). Gián đoạn một lần, ≤ 10 s, không gửi lại thao tác.
- Máy chưa vào Wi-Fi: không làm gì, giữ bản ghi, ghi một dòng log.
- Ghi một dòng log/sự kiện daemon "đã bật lại Wi-Fi cho <máy>". Không gửi thông báo (người dùng vừa cắm cáp, họ đang ở đó).

### 7. Mất Wi-Fi hẳn

- Máy đang điều khiển chỉ còn Wi-Fi và kết nối đó mất: đi luồng offline có sẵn (`OFFLINE_ALERT_MIN`, notify #14).
- **Thời gian chờ trước khi đổi máy** (giống iOS D11, `ICTL_WIFI_HANDOFF_SECS`, mặc định 30 s): máy có bản ghi Wi-Fi biến mất thì instance mặc định không bị ghim chưa chuyển sang máy khác trong 30 s. Như vậy một lần Wi-Fi chập chờn không làm đổi máy giữa chừng. Biến môi trường dùng chung tên với iOS.
- Thông báo `DeviceOffline` cho máy có bản ghi Wi-Fi thêm một câu: "Nếu máy vừa khởi động lại hoặc đổi mạng thì kết nối Wi-Fi (adb tcpip) đã mất: cắm USB một lần, daemon sẽ tự bật lại." Không thêm loại sự kiện mới, giữ nguyên chống trùng và thời điểm của #14.

### 8. `wifi off [device]`

- Chọn máy như iOS: có thể chỉ rõ máy đang offline theo id, hoặc lấy bản ghi duy nhất.
- Xoá bản ghi trước, rồi `host:disconnect:<addr>`. Nếu máy còn tới được (USB hoặc Wi-Fi), mở service `usb:` để adbd thôi nghe cổng 5555 (adbd khởi động lại; agent khởi động lại qua USB nếu còn cáp).
- Máy đang điều khiển chỉ qua Wi-Fi thì sau `wifi off` sẽ offline, giống iOS. Kết quả nói rõ điều đó.
- Tắt cổng thất bại (máy không tới được) thì vẫn báo đã tắt Wi-Fi ở máy tính này, kèm câu "cổng 5555 trên máy sẽ đóng khi máy khởi động lại".

### 9. `wifi list`

- Các bản ghi trong phạm vi của instance (giống iOS `wifi_list`): `<id> · <ip:5555> · <đang nối qua Wi-Fi | chưa tới được | instance khác đang giữ>`.
- Không có bản ghi nào: "Chưa bật Wi-Fi cho máy nào."
- `devices` hiện các link như hôm nay (usb, wifi) theo quy tắc mục 2.

### 10. CLI, tài liệu, kiểm tra

- Bỏ `wifi` khỏi `ios_only_name` (`apps/iphone-control/src/main.rs`). Câu `about` của lệnh nói chung cho cả hai nền tảng.
- Daemon Android trả lời `Request::Wifi`/`WifiList` thay vì từ chối (`dispatch.rs`). Giống iOS (`ictl-tasks` dùng chung, không đổi): `wifi on` bị từ chối khi có tác vụ AI đang chạy (bật Wi-Fi sẽ làm agent khởi động lại giữa tác vụ); `wifi off` thì không bị chặn. Tài liệu nói: bật Wi-Fi trước khi bắt đầu tác vụ, hoặc khi tác vụ đang tạm dừng/được tiếp quản. Session dùng tool trực tiếp (không mở tác vụ) chạy `wifi on` lúc nào cũng được.
- Tài liệu cho người dùng: thêm mục Wi-Fi cho Android (bật, rút cáp, nhiều máy, giới hạn, bảo mật). CHANGELOG. Các dòng mới trong `docs/dev/regression-cases.md` (phiên song song #9 cũng thêm dòng: ai merge sau thì đánh số lại).
- Test với `fake_adb`: thêm `host:connect`, `host:disconnect`, service `tcpip:`/`usb:`, và endpoint mạng xuất hiện hay biến mất. Phải phủ được: rút cáp không reset agent; cắm lại không reset agent; Wi-Fi rớt khi còn cáp thì khởi động lại qua USB; endpoint mạng lạ bị bỏ qua; serial không khớp thì từ chối; hai instance không giành nhau; thời gian chờ 30 s trước khi đổi máy.
- Test thêm: rút cáp giữa một lần đọc thì đọc được thử lại qua Wi-Fi và thành công; rút cáp giữa một thao tác thì thao tác không bị gửi lại; tự bật lại không chạy khi có tác vụ AI đang mở; serial không khớp ở địa chỉ đã nhớ thì ngừng tự nối lại.
- Kiểm tra trên thiết bị (Pixel, khi người dùng cho phép): `wifi on` → rút cáp giữa một loạt thao tác (đo gián đoạn, đếm thao tác không bị lặp) → cắm lại (agent không khởi động lại) → giả Wi-Fi rớt khi còn cáp bằng `host:disconnect` (không đụng Wi-Fi của máy hay router) → `wifi off` (cổng đóng). Khôi phục trạng thái máy sau khi xong (agent dừng, `wifi off`, cổng về USB).

## Để lại cho người làm

- Đọc IP: lệnh và cách parse chính xác (`ip addr` của wlan0; máy có nhiều interface Wi-Fi thì lấy cái đang có IPv4 đầu tiên). Kiểm chứng tên prop cổng tcp trên Pixel (`service.adb.tcp.port`; có máy dùng `persist.adb.tcp.port`).
- Thời gian chờ USB quay lại sau `tcpip` và chờ endpoint Wi-Fi lên `device` (đề xuất tối đa 10 s mỗi bước).
- Cách tách `Current` thành kết nối giữ agent và đường lưu lượng trong `core.rs`/`supervise.rs`/`dev.rs`, miễn giữ đúng mục 4.
- Câu chữ zh/en chính xác, theo giọng của các câu hiện có.
