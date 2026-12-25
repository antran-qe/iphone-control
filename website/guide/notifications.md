---
description: "为 iphone-control 配置 Telegram、Bark 或 Slack 推送通知（iPhone 和 Android 都支持），在设备离线、重启等待解锁、自动重签失败、adb 未授权、agent 起不来或守护进程异常时及时告警。"
---

# 通知

手机需要你处理时，守护进程会推送通知：支持 Telegram、Bark、Slack，iPhone 和 Android 都能用。配了哪个渠道就发哪个，都不配就不发。

下表里和重签、Apple ID、签名证书、WDA 有关的通知只出现在用 WDA 的设备上；iOS 27 及以上的原生控制不会有。

## 什么时候通知（iPhone 和 iPad）

Android 的事件见下面[单独一节](#android)。

| 事件 | 适用路线 | 去重 / 冷却 | 恢复通知 | 建议处理 |
|---|---|---|---|---|
| **重签失败** (`resign`) | 仅 WDA | 20 小时内不重复 | — | 看 `status` 错误；会话失效时重跑 `login` |
| **Apple ID 会话失效** (`session`，每天检查一次；网络/Anisette 瞬断会自动重试并在 1 小时后复查，不误报) | 仅 WDA | 20 小时内不重复 | — | 运行 `iphone-control login` 重新登录 |
| **重启后要输 UI 自动化密码** (`pin`) | 仅 WDA | 推一次直至恢复 | ✅ WDA 已恢复 (`pin-recovered`) | 在手机上输入锁屏密码 |
| **签名证书换了** (`cert`，新建或吊销了旧证书) | 仅 WDA | 每次都推 | — | 本机受影响设备会自动重签；其他机器或侧载工具需在那边重签（见[常见问题](../troubleshoot/faq#cert)） |
| **自动解锁失败已停用** (`unlock`) | iPhone/iPad（Android 上同样的通知见[下文](#android)） | 每台设备推一次（停用后这台不再尝试，直至 `unlock-reset`） | — | 先人工解锁并核对密码，见[自动解锁](./auto-unlock) |
| **Wi-Fi 身份校验失败已停用** (`wifi-identity`) | 经 Wi-Fi | 推一次直至经 USB 重新配对/授权 | — | Wi-Fi TLS 证书公钥或握手签名与配对记录不符，守护进程已阻断该设备的无线连接；排查局域网异常后经 USB 重配并重新 `wifi on` |
| **手机离线超阈值** (`offline`，默认 10 分钟；Wi-Fi 离线也走 `offline`，仅通知文案不同) | 全部 | 推一次直至恢复 | ✅ 恢复在线 (`online`) | USB：检查数据线、供电上限和主机；Wi-Fi：手机可能锁屏休眠或断网，按电源键唤醒或插回 USB |
| **守护进程异常退出 / 看门狗重启** (`daemon`) | 全部 | **30 分钟冷却**（持久化在 `run-state.json`，冷却后汇总合并次数与近 1 小时重启数） | — | 看 `status` 或 `logs/daemon.log` 排查原因；正常停止、手动 `service restart` 与升级不会触发 |
| **AI 任务在等你确认** (`task-waiting`) | 全部 | 每个问题推一次 | — | 打开控制台同意或拒绝；不答复的话任务会一直等着。只发任务标题和它要做的动作，各截到 80 个字符 |

除 `daemon` 的冷却状态持久化在 `run-state.json` 外，其余去重记录仅存内存（守护进程重启后清空，未解决的问题会再推一次）。设备相关通知的标题会带上手机名称（手机「设置 › 通用 › 关于本机」中的名称，如「我的 iPhone 已离线 10 分钟」），多台设备时一眼可辨，见[多台设备](./multi-device)。

## 设置

最简单的是在引导里设：首次运行 `iphone-control` 时会问，以后运行 `iphone-control setup --reconfigure` 选「通知」。选 Bark、Telegram 或 Slack，填 key、token 或 webhook 地址（输入不显示），填好后会发一条测试通知，并重启守护进程让设置生效。iPhone 和 Android 都有这一步。选定一个渠道会把文件里其他渠道的设置清掉；自己手动填了几个，守护进程就往每个填了的渠道都发。

也可以手动写进[设置文件](./configuration#settings-file) `~/.config/iphone-control/env`，改完运行 `iphone-control service restart`。

## Bark

```ini
BARK_SERVER=https://api.day.app   # 自建 Bark 服务时改成自己的地址
BARK_KEY=你的key
```

## Slack

Incoming Webhook 往一个 Slack 频道发消息，不需要机器人 token，也不用配权限。

1. 打开 [api.slack.com/apps](https://api.slack.com/apps)，点 **Create New App**，选 **From scratch**，起个名字（比如 "iphone-control"）并选好工作区。
2. 在 **Incoming Webhooks** 里打开 **Activate Incoming Webhooks**，再点 **Add New Webhook to Workspace**，选要接收通知的频道。
3. 复制 **Webhook URL**，粘贴到 `iphone-control setup --reconfigure`（选「通知」，再选 Slack）。输入不会显示，只接受以 `https://hooks.slack.com/` 开头的地址；直接回车就放弃。

也可以自己写进[设置文件](./configuration#settings-file)，再运行 `iphone-control service restart`：

```ini
SLACK_WEBHOOK_URL=https://hooks.slack.com/services/T000/B000/XXXX   # 占位符，换成你自己的 webhook 地址（保密）
```

::: warning webhook 地址是秘密
谁拿到它，谁就能往这个频道发消息。它只存在设置文件 `~/.config/iphone-control/env`（权限 0600）里，不会被打印出来（`status`、`doctor`、日志和报错里都没有，发送失败时的日志也不带它），控制台的 AI agent 也看不到。万一泄露，到 Slack 应用的 **Incoming Webhooks** 里撤销它，再新建一个。
:::

一条消息是加粗的标题，下面是正文。`&`、`<`、`>` 会被转义，所以任务名之类的文字不会变成链接或 @ 提醒。

## Telegram

```ini
TG_BOT_TOKEN=123456:ABC...
TG_CHAT_ID=你的chat id
```

## Android

Android 守护进程有自己的一套通知，走同样的渠道。每条通知里手机用型号称呼（比如 "Pixel 8a"），模拟器用 AVD 名，从不带序列号。没配渠道时，通知只写进守护进程的日志。

| 事件 | 什么时候 | 去重 / 冷却 | 恢复通知 | 建议处理 |
|---|---|---|---|---|
| **手机离线超阈值** (`offline`) | 被测设备（最近一次控制的那台）连续 `OFFLINE_ALERT_MIN` 分钟不可用（默认 10，`0` 关闭），即使守护进程这期间已经换去控制另一台。守护进程启动以来这么久都没控制过任何设备，则改发一条：adb 一台设备都没列出时是「没有安卓设备」，有设备但一台都没控制时是「没有控制安卓设备」（见下文） | 推一次直至恢复 | ✅ 重新连上 (`online`) | 检查 USB 线或无线调试，以及手机是否没电关机 |
| **自动解锁已停用** (`unlock`) | 存的 PIN 输完手机仍锁着，或输入途中出错、无法确认是否已提交 | 每台设备推一次（直至 `unlock-reset`） | — | 手动解锁，用 `iphone-control passcode set` 核对 PIN，再运行 `iphone-control unlock-reset`，见[自动解锁](./auto-unlock) |
| **adb 需要授权** (`trust`) | 没有可用的设备，而有一台在等着允许 USB 调试（unauthorized） | 推一次直至授权 | — | 在手机上点「允许」；在开发者选项里打开「停用 adb 授权超时功能」，免得授权过期后再问 |
| **Agent 起不来** (`agent`) | UiAutomator2 agent 在同一台设备上连续启动 3 次都没就绪（加上每次之间的等待，约 3～4 分钟）；通知里带最后一次的错误 | 推一次直至恢复 | ✅ agent 已恢复 (`agent-back`) | 运行 `iphone-control doctor`；守护进程会继续重试 |
| **守护进程异常重启** (`daemon`) | 上一个守护进程没正常停止就退出了（崩溃、被杀、断电） | **30 分钟冷却**（记在实例数据目录的 `android-run-state.json` 里，写在磁盘上；冷却期内的重启会合并汇总） | — | 看 `status` 或 `logs/daemon.log`；正常停止、手动 `service restart` 与升级不会触发 |
| **AI 任务在等你确认** (`task-waiting`) | 任务要你确认，一直没人答复 | 每个问题推一次 | — | 打开控制台同意或拒绝；不答复的话任务会一直等着 |

补充说明：

- **多台手机时的离线通知。** 被测设备始终是消失的那台，即使守护进程现在控制的是另一台；通知里会写明 agent 现在用的是哪台设备。那台手机回来时，只有发过离线通知才会发「重新连上」，并说明守护进程是否仍在控制另一台（它不会自己切回去，要回去运行 `iphone-control select`）。短于阈值的掉线从不通知。已知的缺口：有过被测设备之后，你选了或固定了一台一直没出现的设备，目前不会为它报警。
- **启动以来没控制过设备。** adb 一台设备都没列出时，通知说没找到安卓设备，让你检查 USB 线和 USB 调试。有设备（能用或不能用）但守护进程一台都没控制时，比如固定或选定的那台不在而另一台在、或所有设备都归别的实例，通知说找到了设备但一台都没控制，附上能说明原因的守护进程状态（比如设备在哪个实例手里），并指向 `iphone-control status` 和 `iphone-control select`。两种情况两条都不发：手机在等着允许 USB 调试（由 `trust` 通知负责），以及有命名实例时还没给默认实例选设备（这是设计如此，设备在命名实例里照常工作）。不论哪种都只发一次，第一次控制上设备时再发「重新连上」。
- **Agent 起不来。** agent 就绪、或守护进程改去控制另一台设备时，计数重新开始。只因为别的进程占着设备的维护租约而没启动成的那次不算。通知里带的错误中，设备的序列号（以及模拟器 `emulator-5554` 这样的地址）会换成设备名。
- **等你确认的任务。** 只发任务标题和它要做的动作，各截到 80 个字符，不含详情。
- 去重记录都只存在内存里，上面的重启标记文件除外。

## 测试

```bash
iphone-control notify-test            # 每类事件各发一条，标题带「[测试]」（英文界面是 "[test]"）
iphone-control notify-test offline    # 只发一类
```

可选的类型跟你控制的平台走。iPhone：`resign`、`session`、`pin`、`pin-recovered`、`unlock`、`offline`、`online`、`cert`、`daemon`、`task-waiting`。Android：`offline`、`online`、`unlock`、`trust`、`agent`、`agent-back`、`daemon`、`task-waiting`。没配渠道时命令会说明并且什么都不发；`iphone-control status` 会显示通知是否已配置，Android 上也一样。

::: info 没被拉起或主机宕机时发不了通知
通知由守护进程发出。守护进程异常退出或看门狗触发重启后，后台服务自动拉起的新进程会发重启告警；但如果服务没装/没拉起，或主机直接宕机，仍需要宿主机侧的外部监控，本项目没有提供。
:::
