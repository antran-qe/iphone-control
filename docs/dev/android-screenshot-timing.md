# Android 截图的耗时分布

`iphone_screenshot` 在 Android 上从调用到返回，时间花在哪几段。给控制台画面的决定（[D32](../decisions.md#d32android-控制台的画面转发-uiautomator2-自带的-mjpeg不逐帧截图2026-12-22)，见实施计划 `docs/superpowers/plans/2026-12-22-android-viewer-v1.md`）选方案用的基线：先知道一张截图慢在哪，才知道控制台逐帧取图时哪一段要绕开。

## 怎么测的

`crates/ictl-android-daemon/src/tools/mod.rs` 的 `screenshot` 每次截图打一行 `debug` 日志，target 是 `ictl_android_daemon::timing`，字段单位毫秒（精确到 0.1）：

| 字段 | 这一段是什么 |
|---|---|
| `unlock_check` | `ensure_unlocked_for_look`：看手机有没有锁。1.5 秒内看过解锁的不再问（`UNLOCK_CACHE_TTL`），这时是 0 |
| `display` | `dev.screen()`：读屏幕尺寸和旋转 |
| `agent` | `dev.screenshot_png()`：UiAutomator2 的截图 HTTP 请求，加上返回的 base64 解码 |
| `decode` | `imaging::decode_with_thumb`：PNG 解码并生成缩略图 |
| `encode` | `imaging::answer_decoded`：缩放并编成 JPEG |
| `total` | 从进入 `screenshot` 到图片编好的总时间（不含 MCP 往返和回包的 base64） |

复用上一张图（`max_age_ms`）时没有 `agent` 和 `decode`，这两项记 0。截图失败（读不到屏幕、代理报错）时不打这一行，日志里没有它不代表没有截图请求。下面的数字都是不复用的整屏截图。

打开日志：守护进程的日志过滤器读 `ICTL_LOG`（`apps/iphone-control/src/main.rs`），不读 `RUST_LOG`：

```sh
ICTL_LOG=ictl_android_daemon::timing=debug ICTL_PLATFORM=android IPHONE_UDID=emulator:ictl-ci \
    iphone-control daemon
```

测量方式：守护进程固定在本机模拟器上（做法同 `tests/device/android_ci.sh`，只是那个脚本要求 adb 只列出一台设备），用 `mcp --local` 的 stdio 连上，连续调 10 次 `iphone_screenshot`（不带参数、整屏、不复用），一次返回后立刻调下一次。取这 10 行日志的中位数。

## 结果

- 设备：Android 模拟器，API 36，1080×2424
- 主机：Apple Silicon Mac（arm64），模拟器和守护进程在同一台机器
- 每组 10 次，中位数，毫秒

| 阶段 | debug 构建 | release 构建 |
|---|---:|---:|
| `unlock_check` | 59.0 | 0.0 |
| `display` | 25.5 | 24.5 |
| `agent` | 725.2 | 650.5 |
| `decode` | 189.0 | 19.4 |
| `encode` | 759.5 | 19.3 |
| `total` | 1760.6 | 728.8 |

`total` 的最小到最大：debug 1735.8～1870.4，release 703.4～848.6。

说明：

- `unlock_check` 的中位数只反映是否撞上 1.5 秒缓存。release 下两次截图相隔约 0.75 秒，一半的调用直接命中缓存（0.0），另一半要问一次手机（37.6～69.6）；debug 下相隔约 1.75 秒，每次都问（50.6～80.2）。真正问一次是 40～80 毫秒。
- debug 的 `decode` 和 `encode` 是 `image` 库未优化的速度，没有参考价值，要看 release 那一列。`agent` 和 `display` 是等设备的时间，两种构建差不多（差异在噪声内）。
- 各项中位数之和略小于 `total`（release 约差 15 毫秒）：`total` 还包含线程切换和各段之间的零碎开销。

## 还能快在哪里

只写数字直接指出的地方，这次没有改任何东西。

- **`agent` 是大头。** release 下占 `total` 的约 89%（650.5 / 728.8）。量到的其余几段（`unlock_check`、`display`、`decode`、`encode`）加起来约 63 毫秒，另有约 15 毫秒是各段之间的零碎开销。要缩短一张截图的时间，只有这一段值得动。这一段里 UiAutomator2 自己编 PNG、经 adb 转发的 HTTP 传输、base64 解码各占多少，现在的日志分不开；要往下优化，先把这一段再拆开量。
- **解码和编码在 release 下各约 19 毫秒**，合计 39 毫秒，约 5%。不值得为它改结构。
- **`display` 约 25 毫秒**，每次截图都要读一次尺寸和旋转，约 3%。截图用的旋转是读这一次得到的，所以不能随便省；真要省也只省这 25 毫秒。
- **`unlock_check` 问一次 40～80 毫秒**，1.5 秒缓存内是 0。连续取图（控制台）本来就落在缓存内，不用管；间隔超过 1.5 秒的单次截图每次付这一笔。
- **debug 构建下 `decode` 和 `encode` 合计约 950 毫秒**，占一半以上：在 debug 构建上评估截图速度会得出错误的结论，量速度一律用 release。
- 逐帧取图的上限：release 下一张约 0.73 秒，也就是整屏截图的路线最多约 1.4 帧/秒。要比这更流畅，得绕开 `iphone_screenshot` 这条路，不是调它的某一段。
