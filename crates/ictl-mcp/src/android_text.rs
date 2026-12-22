//! What an agent reads up front about an Android daemon: the server's instructions and the tools' descriptions
//! (spec 5.14). The tools are the iOS ones ([`standard_tools`], [`dev_tools`]) with the same names, parameters,
//! types, defaults, required parameters and annotations; only their words change, where the iOS text speaks of WDA,
//! CoreDevice, the pasteboard, Safari, bundle IDs, the iPad or the passcode, and `iphone_press_button` also takes
//! `back` and `recents`. The web developer tools (`iphone_web_targets`, `iphone_web_eval`) aren't listed: the Android
//! daemon refuses them.

use super::*;
use crate::schema::{dev_tools, standard_tools};

/// The buttons `iphone_press_button` takes on Android
pub(crate) const ANDROID_BUTTONS: [&str; 6] = ["home", "back", "recents", "volume_up", "volume_down", "lock"];

/// The buttons only Android has: a daemon known to be iOS never gets them (spec 5.11)
pub(crate) const ANDROID_ONLY_BUTTONS: [&str; 2] = ["back", "recents"];

/// The server's instructions for an Android daemon ([`instructions`] for iOS)
pub(crate) fn instructions() -> &'static str {
    ictl_l10n::tr!(
        "控制一台通过 adb 连接的真实 Android 手机或 Android 模拟器(USB,或本机上的模拟器)。坐标单位是点(dp),与 iphone_screenshot 图像像素一致。\
操作前先用 iphone_screenshot 或 iphone_list_elements 看清屏幕;能按名字点就优先用 iphone_tap_element。\
游戏、地图等界面没有元素树,只能看截图按坐标操作;小图标、小字看不清时用 iphone_screenshot 的区域放大。\
App 用包名(如 com.android.settings)或包名里唯一的一段指定。iphone_press_button 还能按 back 和 recents。\
没设锁屏方式的手机锁着时,操作前会先解锁;设了 PIN、图案或密码时,请用户自己解锁。每次操作后再截图确认结果。\
涉及付款、删除、发送消息、修改账号或隐私设置的操作,先向用户确认。\
省时间:操作类工具可带 then=elements 或 then=screenshot,等界面稳定后顺带返回操作后的界面,不用再单独调一次;\
几步确定的连续操作(按键、逐级点菜单、填表)用 iphone_batch 一次发完;等页面加载用 iphone_wait_for,不要反复截图。\
接着多台设备时同一时间只控制一台:用 iphone_list_devices 查看,iphone_select_device 切换。",
        "Controls a real Android phone or an Android emulator connected through adb (USB, or an emulator on this computer). Coordinates are in points (dp), the same as the pixels of an iphone_screenshot image. Before acting, look at the screen with iphone_screenshot or iphone_list_elements; prefer iphone_tap_element whenever the target has text. Games, maps and similar screens have no element tree: work from screenshots and coordinates, and zoom into small icons or text with an iphone_screenshot region. Apps are named by package id (e.g. com.android.settings) or a unique part of one. iphone_press_button also takes back and recents. A locked phone without a screen lock is unlocked before an action; with a PIN, pattern or password, ask the user to unlock it. Check the result with a screenshot after each action. Ask the user before anything that pays, deletes, sends a message, or changes account or privacy settings. Save time: action tools accept then=elements or then=screenshot to return the screen once it has settled, without a separate call; send a few predictable steps in a row (keys, menu levels, forms) as one iphone_batch; wait for a page with iphone_wait_for instead of repeated screenshots. With several devices connected only one is controlled at a time: see them with iphone_list_devices, switch with iphone_select_device."
    )
}

/// The tools for an Android daemon ([`tools_with`] for iOS): the standard ones, plus the developer tools but the web
/// ones when `dev`
pub(crate) fn tools(dev: bool) -> Vec<Tool> {
    let mut v = standard_tools();
    if dev {
        v.extend(dev_tools().into_iter().filter(|t| !matches!(&*t.name, "iphone_web_targets" | "iphone_web_eval")));
    }
    for t in &mut v {
        reword(t);
    }
    v
}

/// [`crate::schema::action_desc`] for Android: the same ending, but the unlocking is the Android daemon's
fn action_desc(body: &str, example: &str, alert: bool) -> String {
    let mut s = ictl_l10n::trf!(
        "{body}\n\n返回:一行结果文字,例如「{example}」。",
        "{body}\n\nReturns: one line of result text, e.g. “{example}”."
    );
    if alert {
        s += ictl_l10n::tr!(
            "不带 then 时,如果系统弹窗挡着屏幕,结果里会提醒(这时操作落在了弹窗上)。",
            " Without then, the result warns if a system alert covers the screen (the action then landed on the alert)."
        );
    }
    s += ictl_l10n::tr!(
        "传 then=elements 或 then=screenshot 会等界面稳定后附上操作后的元素列表或截图,省一次单独的调用。\
没设锁屏方式的手机锁着时会先解锁。",
        " With then=elements or then=screenshot it waits for the screen to settle and attaches the element list or screenshot after the action, saving a separate call. A locked phone without a screen lock is unlocked first."
    );
    s
}

/// The description of `t` and of some of its parameters
fn set(t: &mut Tool, desc: String, params: &[(&str, &str)]) {
    t.description = Some(desc.into());
    if params.is_empty() {
        return;
    }
    let schema = std::sync::Arc::make_mut(&mut t.input_schema);
    if let Some(props) = schema.get_mut("properties").and_then(Value::as_object_mut) {
        for (k, d) in params {
            if let Some(p) = props.get_mut(*k).and_then(Value::as_object_mut) {
                p.insert("description".into(), Value::from(*d));
            }
        }
    }
}

/// The `app` parameter of launching and quitting
fn app_param() -> (&'static str, &'static str) {
    (
        "app",
        ictl_l10n::tr!(
            "包名(如 com.android.settings),或包名里只有一个 App 含有的一段(如 chrome)",
            "package id (e.g. com.android.settings), or a part of one that only one app's package id contains (e.g. chrome)"
        ),
    )
}

/// The Android words of the tool `t`
fn reword(t: &mut Tool) {
    match &*t.name {
        "iphone_status" => set(
            t,
            ictl_l10n::tr!("查看手机和服务的状态:控制代理(UiAutomator2)是否就绪、是否锁屏、当前前台 App 的包名、\
屏幕尺寸(点)、Android 版本和厂商、守护进程状态。\n\n何时用:开始操作前确认手机可用;操作报错、怀疑连接异常或手机锁屏时排查。\
代理未就绪或不可用时会说明原因与受影响功能。只读,不改变手机状态。", "Show the state of the phone and the service: whether the control agent (UiAutomator2) is ready, whether the phone is locked, the package id of the foreground app, the screen size (points), the Android version and maker, and the daemon state.\n\nWhen to use: to check that the phone is usable before starting; to investigate when actions fail or the agent or lock screen seem to be in the way. When not ready or when the agent is unavailable it says why and which features are affected. Read-only, doesn't change the phone.")
                .into(),
            &[],
        ),
        "iphone_screenshot" => set(
            t,
            ictl_l10n::tr!("截取当前屏幕,返回 JPEG 图像和一行说明。图像已缩放到点尺寸,图中像素坐标可直接用于 iphone_tap、iphone_swipe。\n\n\
看不清小图标、小字时,传 x/y/width/height(点,四个要一起给)放大这块区域:从原始高清截图裁剪,小区域再额外放大。\
返回文字里有放大倍数,图中坐标换算回屏幕点:x + 像素/倍数。\n\n\
何时用:游戏、地图、图片等没有元素树的界面,或要确认画面效果时。只想知道有哪些按钮、文字,iphone_list_elements 更快更省上下文。\
操作后要看结果时,优先给操作工具带 then=screenshot。App 标为安全的界面(FLAG_SECURE,如银行、输入密码的页面)截出来是黑的。\
只读:不改变界面,但没设锁屏方式的手机锁着时会先解锁。", "Capture the current screen and return a JPEG image plus a line of explanation. The image is scaled to points, so its pixel coordinates can be used directly with iphone_tap and iphone_swipe.\n\nTo read small icons or text, pass x/y/width/height (points, all four together) to zoom into that region: it is cropped from the full-resolution capture, and small regions are enlarged further. The text gives the zoom factor; convert image coordinates back to screen points with x + pixel / factor.\n\nWhen to use: screens without an element tree (games, maps, images), or to check how something looks. To find out which buttons and texts are there, iphone_list_elements is faster and uses less context. To see the result of an action, prefer then=screenshot on the action tool. Screens an app marks as secure (FLAG_SECURE, such as banking or password screens) come out black. Read-only: doesn't change the screen, but a locked phone without a screen lock is unlocked first.")
                .into(),
            &[],
        ),
        "iphone_list_elements" => set(
            t,
            ictl_l10n::tr!("列出屏幕上带文字的界面元素,每行一个:类型、标签、名字、值、中心点坐标、尺寸(点)。\n\n\
何时用:找按钮、输入框、列表项的文字和位置,比截图快、省上下文;找到后用 iphone_tap_element 按文字点。\
游戏、地图等没有元素树的界面这里是空的,改用 iphone_screenshot。\n\n\
注意:按坐标判断是否在屏幕内,被弹窗遮住的元素也可能列出来,不确定时截图核对。\
只读:不改变界面,但没设锁屏方式的手机锁着时会先解锁。", "List the UI elements on screen that carry text, one per line: type, label, name, value, center point and size (points).\n\nWhen to use: to find buttons, text fields and list items with their text and position; faster than a screenshot and uses less context. Then tap one by its text with iphone_tap_element. Games, maps and other screens without an element tree return nothing here; use iphone_screenshot.\n\nNote: visibility is judged by position, so elements hidden behind an alert can still be listed; check with a screenshot when in doubt. Read-only: doesn't change the screen, but a locked phone without a screen lock is unlocked first.")
                .into(),
            &[],
        ),
        "iphone_scroll_collect" => {
            let desc = t.description.clone().unwrap_or_default().into_owned();
            set(
                t,
                desc,
                &[(
                    "x",
                    ictl_l10n::tr!(
                        "在哪个横坐标上下滑（点），默认屏幕正中。双栏界面（平板或折叠屏上的设置）只滚动手指所在的那一栏：要滚左栏，给左栏里的横坐标",
                        "where to swipe across, in points from the left; the middle of the screen by default. A two-pane screen (Settings on a tablet or a foldable) scrolls only the pane swiped in: for the left pane, an x inside it"
                    ),
                )],
            )
        }
        "iphone_tap" => set(
            t,
            action_desc(
                ictl_l10n::tr!("点击屏幕上的一个坐标(单位是点,与 iphone_screenshot 全屏图的像素一致,左上角为原点)。\n\n\
何时用:目标没有文字(图标、图片)、在游戏或地图里,或 iphone_list_elements 里找不到它时。\
带文字的按钮、列表项优先用 iphone_tap_element,界面布局变了也点得准。按住用 iphone_long_press,滚动用 iphone_swipe。\n\n\
行为:单指按下约 0.05 秒后抬起,点一次(count 大于 1 时在同一点连点)。不检查坐标上是什么,点之前先截图确认位置。\
经控制代理(UiAutomator2)点击,代理不可用时报错并说明原因。", "Tap a point on the screen (in points, the same as the pixels of a full-screen iphone_screenshot, origin at the top left).\n\nWhen to use: the target has no text (icon, image), is in a game or map, or can't be found with iphone_list_elements. For buttons and list items with text prefer iphone_tap_element, which keeps working when the layout changes. Use iphone_long_press to hold and iphone_swipe to scroll.\n\nBehavior: one finger down for about 0.05 s, then up; a single tap (several at the same point with count above 1). It doesn't check what is at that point, so look at a screenshot first. It taps through the control agent (UiAutomator2); if the agent is unavailable it fails and says why."),
                ictl_l10n::tr!("已点击 (120,300)", "Tapped (120,300)"),
                true,
            ),
            &[],
        ),
        "iphone_tap_element" => set(
            t,
            action_desc(
                ictl_l10n::tr!("按文字点击界面元素:先找标签/名字与 text 完全相同的,找不到再找包含 text 的。\
中心被悬浮栏、键盘等盖住时改点没被盖住的部分,整个被盖住就不点。\n\n\
何时用:按钮、列表项、标签页等带文字的元素,优先用它而不是按坐标点。不确定文字怎么写时先 iphone_list_elements。\
没有文字的图标、游戏、地图用 iphone_tap。\n\n\
行为:没找到、index 超出匹配个数或整个被盖住时不点,返回原因(不算出错;在 iphone_batch 里会让批量停下)。", "Tap a UI element by its text: first an exact match of label or name with text, otherwise one that contains text. If its center is covered by a floating bar, the keyboard or similar, it taps an uncovered part; if it is completely covered, it doesn't tap.\n\nWhen to use: buttons, list items, tabs and other elements with text; prefer this over coordinates. If unsure how the text is written, use iphone_list_elements first. For icons without text, games and maps use iphone_tap.\n\nBehavior: when nothing matches, index is beyond the number of matches, or the element is completely covered, it doesn't tap and says why (not an error; inside iphone_batch it stops the batch)."),
                ictl_l10n::tr!("已点击 Button \"确定\"", "Tapped Button \"OK\""),
                true,
            ),
            &[],
        ),
        "iphone_long_press" => set(
            t,
            action_desc(
                ictl_l10n::tr!("在屏幕坐标(点)上单指按住 seconds 秒再抬起,手指不移动。\n\n\
何时用:要长按才出现的操作,例如桌面图标的快捷菜单、消息或图片的上下文菜单、选中文字。\
普通点击用 iphone_tap 或 iphone_tap_element;要移动手指(滚动、拖滑块)用 iphone_swipe。\n\n\
行为:只按一次。按得太短(不到约 0.5 秒)系统可能当成普通点击。长按弹出的菜单不会自己消失,\
下一步先看屏幕(或直接带 then=screenshot)。", "Hold one finger still at a screen point (points) for seconds, then lift.\n\nWhen to use: actions that need a long press, such as app shortcuts on home-screen icons, context menus on messages or images, or selecting text. For normal taps use iphone_tap or iphone_tap_element; to move the finger (scroll, drag a slider) use iphone_swipe.\n\nBehavior: a single press. Too short a press (under about 0.5 s) may count as a normal tap. Menus opened by a long press stay open, so look at the screen next (or pass then=screenshot)."),
                ictl_l10n::tr!("已长按 (200,400) 1 秒", "Long-pressed (200,400) for 1 s"),
                true,
            ),
            &[],
        ),
        "iphone_swipe" => set(
            t,
            action_desc(
                ictl_l10n::tr!("单指从 (from_x, from_y) 按下,用 seconds 秒移到 (to_x, to_y) 后抬起(坐标单位是点)。\n\n\
何时用:滚动列表或页面、左右翻页、拖动滑块。向上滑看下面的内容:from_y 大、to_y 小(例如 y 从 700 滑到 300);\
向左滑看右边的内容:from_x 大、to_x 小。点击用 iphone_tap,原地按住用 iphone_long_press。\n\n\
行为:seconds 越小滑得越快,快滑会带惯性多滚一段;要精确移动(滑块)把 seconds 调到 1 秒左右。\
滑完会等列表停止滚动(最多 2.5 秒)再返回,还在滚就在结果里说明。经控制代理(UiAutomator2)滑动,代理不可用时报错并说明原因。", "One finger down at (from_x, from_y), moving to (to_x, to_y) over seconds, then up (coordinates in points).\n\nWhen to use: scroll a list or page, page left or right, drag a slider. To see content further down, swipe up: from_y large, to_y small (e.g. y from 700 to 300); to see content to the right, swipe left: from_x large, to_x small. Use iphone_tap to tap and iphone_long_press to hold in place.\n\nBehavior: the smaller seconds, the faster the swipe; a fast swipe keeps scrolling with momentum. For precise moves (sliders) use about 1 second. It waits until the list stops scrolling (up to 2.5 s) before returning and says so if it is still moving. It swipes through the control agent (UiAutomator2); if the agent is unavailable it fails and says why."),
                ictl_l10n::tr!("已滑动 (215,700) → (215,300)", "Swiped (215,700) → (215,300)"),
                true,
            ),
            &[],
        ),
        "iphone_type_text" => set(
            t,
            action_desc(
                ictl_l10n::tr!("在当前获得焦点的输入框里输入文字(支持中文),默认接在框里已有文字后面。replace=true 替换当前聚焦输入框的全文(text 为空时清空),读回全文一致才按回车;密码框也能替换,但读不回,写完直接按回车。submit=true 时末尾按回车。\n\n\
何时用:搜索框、表单、聊天框等。要先点中输入框让键盘弹出;屏幕上没有键盘时报错,什么都不输。\
回车可能会发送消息或提交表单,发送前先向用户确认。\n\n\
行为:控制代理用 setText 把文字写进输入框(任何语言),输完会读回输入框核对;对不上就报错,也不按回车。\
输入框不接受 setText 时(游戏、自绘控件、部分网页)改用 adb 的 input text 在光标处输入,只限 ASCII,其他文字报错、什么都不输。\
密码框从不读回,也从不经 input text 输入;已有内容的密码框不能接着输入,要重输用 replace。", "Type text into the focused text field (any language, including Chinese), after the text already in it by default. replace=true replaces the contents of the focused field (empty text empties it), and presses Return only once the field reads back as exactly the text; a password field can be replaced too, but can't be read back, so Return follows the write without a check. With submit=true it presses Return at the end.\n\nWhen to use: search boxes, forms, chat fields. Tap the field first so the keyboard comes up; with no keyboard on screen it fails and types nothing. Return may send a message or submit a form, so ask the user before sending.\n\nBehavior: the control agent writes the text into the field with setText (any language) and reads the field back afterwards; if it doesn't match, it reports an error and doesn't press Return. A field that doesn't take setText (games, custom views, some web pages) gets adb's input text instead, at the cursor and for ASCII only: other text is refused and nothing is typed. Password fields are never read back and never typed through input text; a password field that already holds text can't be added to: retype it with replace."),
                ictl_l10n::tr!("已输入 4 个字符,并按了回车", "Typed 4 characters and pressed Return"),
                true,
            ),
            &[(
                "replace",
                ictl_l10n::tr!(
                    "替换当前聚焦输入框的全文,text 为空时清空输入框。经控制代理一次写入新的全文,读回一致才按回车;密码框也整段写入,但读不回,写完直接按回车;默认接在已有文字后面输入",
                    "replace all text in the focused field; with empty text, empty it. The control agent writes the new text in one go and Return waits until the field reads back as it; a password field is written whole too, but can't be read back, so Return follows right away; defaults to typing after the text already there"
                ),
            )],
        ),
        "iphone_press_button" => {
            set(
                t,
                action_desc(
                    ictl_l10n::tr!("按键:home(回主屏幕)、back(返回)、recents(最近任务)、volume_up、volume_down、lock(锁屏)。\n\n\
何时用:离开当前 App 回主屏幕用 home(App 留在后台,要彻底关掉用 iphone_terminate_app);回上一页或收起键盘、菜单用 back;\
打开最近任务切换 App 用 recents;调音量;锁屏。\
锁屏后设了 PIN、图案或密码的话,要请用户自己解锁;没设锁屏方式的话,下一个操作会先解锁。\n\n\
行为:home 只按一次,会等主屏真的到前台再返回;系统弹窗挡着时这一下不会生效,不会再按,结果里提示先点弹窗上的按钮;前台还是别的 App 时结果里会说明。", "Press a button: home (go to the home screen), back (go back), recents (recent apps), volume_up, volume_down, lock (lock the screen).\n\nWhen to use: leave the current app with home (the app stays in the background; use iphone_terminate_app to quit it); go back a screen or close the keyboard or a menu with back; open the recent apps to switch apps with recents; change the volume; lock the phone. After locking, with a PIN, pattern or password the user has to unlock it; without a screen lock, the next action unlocks first.\n\nBehavior: home is pressed once and waits until the home screen is really in front before returning; while a system alert covers the screen that press has no effect, so it isn't pressed again and the result says to tap a button on the alert first; if another app is still in front, the result says so."),
                    ictl_l10n::tr!("已按 home", "Pressed home"),
                    false,
                ),
                &[(
                    "button",
                    ictl_l10n::tr!(
                        "home、back、recents、volume_up、volume_down 或 lock",
                        "home, back, recents, volume_up, volume_down or lock"
                    ),
                )],
            );
            let schema = std::sync::Arc::make_mut(&mut t.input_schema);
            if let Some(b) = schema.get_mut("properties").and_then(|p| p.get_mut("button")).and_then(Value::as_object_mut)
            {
                b.insert("enum".into(), json!(ANDROID_BUTTONS));
            }
        }
        "iphone_list_apps" => set(
            t,
            ictl_l10n::tr!("列出已安装的 App,每行一个,按包名列出(名字一栏也是包名)。\n\n\
何时用:iphone_launch_app、iphone_terminate_app 报「找不到名为…的 App」或有多个 App 匹配时,查准确的包名。\
默认只列用户装的 App;设置、相机等系统 App 要 include_system=true(要多花几秒)。结果有缓存。只读。", "List installed apps, one per line, by package id (the name column is the package id too).\n\nWhen to use: when iphone_launch_app or iphone_terminate_app report “No app named …” or that several apps match, to look up the exact package id. By default only user-installed apps; system apps such as Settings or Camera need include_system=true (takes a few seconds longer). Results are cached. Read-only.")
                .into(),
            &[],
        ),
        "iphone_launch_app" => set(
            t,
            action_desc(
                ictl_l10n::tr!("启动 App 并切到前台。app 不是完整包名时在已安装 App 的包名里找含有它的,正好一个才启动;没有或有多个会报错,提示用 iphone_list_apps 查看。\n\n\
何时用:打开某个 App。要直接进网页或 App 里的某个页面用 iphone_open_url。\
要确保从首页开始,先用 iphone_terminate_app 结束它再启动。\n\n\
行为:等 App 真的到前台才返回(最多约 8 秒);\
被系统弹窗(如权限请求)挡住或启动慢时,结果里会说明。", "Launch an app and bring it to the foreground. An app that isn't a full package id is looked up among the installed apps' package ids: exactly one must contain it; with none or several it fails and suggests iphone_list_apps.\n\nWhen to use: to open an app. To go straight to a web page or a screen inside an app, use iphone_open_url. To be sure it starts from its first screen, quit it with iphone_terminate_app first.\n\nBehavior: it returns once the app is really in front (up to about 8 s); if a system alert (such as a permission prompt) blocks it or it starts slowly, the result says so."),
                ictl_l10n::tr!("已启动 com.android.settings", "Launched com.android.settings"),
                true,
            ),
            &[app_param()],
        ),
        "iphone_terminate_app" => set(
            t,
            action_desc(
                ictl_l10n::tr!("强制停止 App(force-stop),相当于在最近任务里把它划掉。app 不是完整包名时在已安装 App 的包名里找含有它的,没有或有多个会报错。\n\n\
何时用:App 卡住或状态不对,或者想让下次 iphone_launch_app 从首页冷启动。只想离开 App 用 iphone_press_button 按 home,App 留在后台。\n\n\
行为:App 里没保存的输入、正在播放的内容会丢失。App 本来没在运行也不报错。结束的是前台 App 时会回到主屏幕。", "Force-stop an app, like swiping it away in the recent apps. An app that isn't a full package id is looked up among the installed apps' package ids; with none or several matching it fails.\n\nWhen to use: the app is stuck or in a wrong state, or the next iphone_launch_app should cold-start it on its first screen. To just leave the app, press home with iphone_press_button; the app stays in the background.\n\nBehavior: unsaved input and anything playing is lost. No error if the app wasn't running. Stopping the foreground app returns to the home screen."),
                ictl_l10n::tr!("已结束 com.android.settings", "Terminated com.android.settings"),
                false,
            ),
            &[app_param()],
        ),
        "iphone_open_url" => set(
            t,
            action_desc(
                ictl_l10n::tr!("用系统的 VIEW intent 打开网址或 URL Scheme:http/https 网页在默认浏览器打开,URL Scheme 打开对应的 App。\n\n\
何时用:直接进入某个网页或 App 里的某个页面,比启动 App 再一级级点快。只想打开 App 用 iphone_launch_app。\n\n\
行为:有多个 App 能打开时系统可能先弹窗问用哪个,带 then=screenshot 确认。", "Open a web address or URL scheme with the system's VIEW intent: http/https pages open in the default browser, URL schemes open their app.\n\nWhen to use: to go straight to a web page or a screen inside an app, faster than launching the app and tapping through. To just open an app use iphone_launch_app.\n\nBehavior: when several apps can open it the system may first ask which one to use; check with then=screenshot."),
                ictl_l10n::tr!("已打开 https://example.com", "Opened https://example.com"),
                true,
            ),
            &[],
        ),
        "iphone_wait_for" => set(
            t,
            ictl_l10n::tr!("等含指定文字的元素出现或消失。默认等出现；state=disappeared 时等当前界面没有匹配项。超时报错。\n\n\
何时用:操作后要等加载时代替反复截图轮询,每 0.3 秒查一次,不占上下文。输入框里的字不算(刚输入的搜索词不会被当成结果)。\
只读:不改变界面,但没设锁屏方式的手机锁着时会先解锁。", "Wait for visible UI text to appear (the default), or use state=disappeared to wait for a screen without a match. Returns an error on timeout.\n\nWhen to use: after an action, to wait for loading instead of polling with screenshots; it checks every 0.3 s and uses no context meanwhile. Text inside input fields doesn't count (a search term just typed isn't taken for a result). Read-only: doesn't change the screen, but a locked phone without a screen lock is unlocked first.")
                .into(),
            &[],
        ),
        "iphone_list_devices" => set(
            t,
            ictl_l10n::tr!("列出经 adb 连接的全部 Android 手机和模拟器,每行一台:设备名(型号 Android 版本, id),id 是真机的序列号或 emulator:<AVD 名>,标出正在控制哪台。\n\n\
何时用:接着多台设备、要确认操作落在哪台,或切换前查设备名和 id。同一时间只控制一台,其他工具都作用在正在控制的那台上。只读。", "List all Android phones and emulators connected through adb, one per line: Name (model Android version, id), where the id is a phone's serial number or emulator:<AVD name>; marks the one being controlled.\n\nWhen to use: with several devices connected, to check which one actions go to, or to look up names and ids before switching. Only one device is controlled at a time; all other tools act on it. Read-only.")
                .into(),
            &[("links", ictl_l10n::tr!("包含各设备的连接线路（USB、Wi-Fi、模拟器）", "Include each device's connections (USB, Wi-Fi, emulator)"))],
        ),
        "iphone_select_device" => set(
            t,
            ictl_l10n::tr!("改为控制另一台设备,之后所有工具都作用在它上面,守护进程重启后还记得。device 是设备 id(真机的序列号或 emulator:<AVD 名>)或设备名(设备名包含这段文字且只有一台也行),\
auto 表示取消选定、改回自动选(正在控制的那台断开才换)。\n\n\
何时用:接着多台设备、要操作的不是正在控制的那台。先用 iphone_list_devices 看有哪几台。\n\n\
行为:切换后先用 iphone_status 确认就绪:控制代理(UiAutomator2)启动要几秒。设了 IPHONE_UDID 时不能切换。\n\n\
返回:一行结果文字,例如「已切换到 Pixel 8a(Pixel 8a Android 16,0A1B2C3D4E5F)」。", "Control another device from now on: all tools act on it, and the daemon remembers it across restarts. device is a device id (a phone's serial number or emulator:<AVD name>) or device name (part of the name works if only one device matches); auto clears the selection and goes back to automatic (switches only when the controlled device disconnects).\n\nWhen to use: with several devices connected, when the one to operate isn't the one being controlled. Look at them with iphone_list_devices first.\n\nBehavior: check readiness with iphone_status after switching: the control agent (UiAutomator2) takes a few seconds to start. Not possible while IPHONE_UDID is set.\n\nReturns: one line of result text, e.g. “Switched to Pixel 8a (Pixel 8a Android 16, 0A1B2C3D4E5F)”.")
                .into(),
            &[(
                "device",
                ictl_l10n::tr!(
                    "设备 id、设备名,或 auto(改回自动选)",
                    "device id, device name, or auto (back to automatic)"
                ),
            )],
        ),
        "iphone_batch" => set(
            t,
            action_desc(
                ictl_l10n::tr!("按顺序执行几步操作,一次调用完成(最多 20 步),某一步出错就停下,说明停在第几步、后面几步没执行。\n\n\
steps 每项是 {\"tool\": 工具名, 其余是该工具的参数},可用:iphone_tap、iphone_tap_element、iphone_long_press、\
iphone_swipe、iphone_type_text、iphone_press_button、iphone_launch_app、iphone_terminate_app、iphone_open_url、\
iphone_wait_for,以及 {\"tool\": \"wait\", \"seconds\": 秒数}(不超过 5)。iphone_tap_element 没点到也会停下。\
执行前先检查全部参数,有错一步都不执行。\n\n\
何时用:结果确定的连续操作(按键、逐级点菜单、填表),每步省一轮往返。每步的结果不确定(点了以后不知道会跳到哪)时,还是一步步来。\
then 在全部做完(或停下)后返回一次界面。", "Run several steps in order in one call (up to 20); stops at the first error and says which step it stopped at and how many didn't run.\n\nEach item of steps is {\"tool\": tool name, plus that tool's parameters}; allowed: iphone_tap, iphone_tap_element, iphone_long_press, iphone_swipe, iphone_type_text, iphone_press_button, iphone_launch_app, iphone_terminate_app, iphone_open_url, iphone_wait_for, and {\"tool\": \"wait\", \"seconds\": n} (up to 5). An iphone_tap_element that taps nothing also stops it. All parameters are checked first; if any is wrong, no step runs.\n\nWhen to use: sequences with predictable results (keys, menu levels, forms), saving a round trip per step. When the outcome of a step is uncertain (you don't know where a tap leads), go step by step. then returns the screen once, after the last step (or where it stopped)."),
                ictl_l10n::tr!("1. iphone_launch_app → 已启动 com.android.settings(每步一行)", "1. iphone_launch_app → Launched com.android.settings (one line per step)"),
                true,
            ),
            &[(
                "steps",
                ictl_l10n::tr!(
                    "要执行的步骤,1 到 20 个,例如 [{\"tool\": \"iphone_tap_element\", \"text\": \"显示\"}, {\"tool\": \"iphone_press_button\", \"button\": \"back\"}]",
                    "the steps to run, 1 to 20, e.g. [{\"tool\": \"iphone_tap_element\", \"text\": \"Display\"}, {\"tool\": \"iphone_press_button\", \"button\": \"back\"}]"
                ),
            )],
        ),
        "iphone_app_logs" => set(
            t,
            ictl_l10n::tr!(
                "读手机的系统日志(logcat),可按 App、日志标签、关键词、时间筛选,每行是 logcat 原样的一条:日期、时间、pid、tid、级别、标签、内容。\n\n\
何时用:App 崩溃、报错、请求失败、界面没反应时,不靠截图找原因。logcat 本来就保留着最近的日志,不用先开始记录:复现问题后调用即可。只读。",
                "Read the phone's system log (logcat), filtered by app, log tag, keyword and time; one line per entry as logcat prints it: date, time, pid, tid, level, tag, message.\n\nWhen to use: when an app crashes, shows an error, a request fails or the UI doesn't respond, to find the cause without screenshots. logcat already keeps the recent log, so nothing has to be started first: reproduce the problem, then call it. Read-only."
            )
            .into(),
            &[
                ("process", ictl_l10n::tr!("App 的包名(如 com.android.settings,只看它的进程),或日志标签里的一段文字;空为全部", "an app's package id (e.g. com.android.settings: its processes only), or text in the log tag; empty for all")),
                ("grep", ictl_l10n::tr!("只要内容或标签包含这段文字的行(不分大小写)", "only lines whose message or tag contains this text (case-insensitive)")),
                ("errors_only", ictl_l10n::tr!("只看 E(Error)和 F(Fatal)级别", "only E (Error) and F (Fatal) levels")),
            ],
        ),
        "iphone_crash_reports" => set(
            t,
            ictl_l10n::tr!(
                "列出手机上的崩溃报告(logcat 的 crash 缓冲区,新的在前,最多 50 个),或用 name 读取其中一份(开头是崩溃的进程和异常)。\n\n\
何时用:App 闪退后找原因。只读。",
                "List the crash reports on the phone (logcat's crash buffer, newest first, at most 50), or read one with name (the start has the crashed process and the exception).\n\nWhen to use: to find out why an app quit unexpectedly. Read-only."
            )
            .into(),
            &[("name", ictl_l10n::tr!("要读取的报告名(来自列表);给了就返回内容", "name of the report to read (from the list); if given, returns its content"))],
        ),
        "iphone_install_app" => set(
            t,
            ictl_l10n::tr!(
                "安装 .apk(覆盖已装的同一 App)。path 是运行守护进程的机器上的路径。\
大的包要一两分钟;有的手机会在屏幕上请用户确认经 USB 安装。",
                "Install an .apk (replacing the same app if installed). path is on the machine that runs the daemon. Large packages take a minute or two; some phones ask on screen to confirm installing over USB."
            )
            .into(),
            &[("path", ictl_l10n::tr!(".apk 文件的路径", "path of the .apk file"))],
        ),
        "iphone_uninstall_app" => set(
            t,
            ictl_l10n::tr!(
                "卸载 App,连同它的数据。app 要写完整的包名。卸载前先问用户。",
                "Uninstall an app, together with its data. app must be the full package id. Ask the user before uninstalling."
            )
            .into(),
            &[("app", ictl_l10n::tr!("完整的包名(如 com.example.app)", "the full package id (e.g. com.example.app)"))],
        ),
        _ => {}
    }
}
