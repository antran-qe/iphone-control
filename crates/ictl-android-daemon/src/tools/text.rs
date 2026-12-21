//! Typing and replacing text (spec 5.7): the agent's `setText` on the focused field, which takes any text; the shell's
//! `input text` (printable ASCII alone) only when the agent took nothing, or no text field has the focus. The field is
//! read back before Return. The iOS daemon's `tools/input/text.rs`, its words. An input that may have landed is never
//! sent again, not even the other way. A password never goes through `input text` (ruling R25): its command line is
//! there for any process on the device to read. A newline in the text presses Return, as on iOS: the text is typed
//! piece by piece, Return between two, each piece after a Return into the field that has the focus then, never
//! through `input text`. With no field focused, a password field on screen keeps `input text` from typing (ruling
//! R34).

use std::time::Duration;

use ictl_android::ops::{AndroidOps, ENTER, FocusedField};
use ictl_behavior::{Failure, Surface as _};
use ictl_protocol::{Delivery, FailureStage};

use super::device;
use crate::core::Inner;
use crate::dev::Dev;
use crate::unlock::ensure_unlocked;

/// After typing, the field is read this many times, [`READBACK_EVERY`] apart, until it holds the text (the iOS
/// daemon's `verify_typed`)
const TYPE_READS: u32 = 2;
/// After a replacement, the field is read this many times (the iOS daemon's `READBACK_TRIES`)
const READBACK_TRIES: u32 = 5;
const READBACK_EVERY: Duration = Duration::from_millis(300);
/// Field kinds whose text the agent sets and reads: the iOS daemon's `REPLACEABLE`
const REPLACEABLE: [&str; 3] = ["TextField", "SearchField", "TextView"];
const SECURE: &str = "SecureTextField";

/// What the read back after typing found (the iOS daemon's `Typed`, without the repair: `setText` writes the whole
/// text at once, and `input text` isn't sent twice)
enum Typed {
    Ok,
    /// Can't be checked: a password field, no readable field, or the read failed
    Unknown,
    /// What the field holds now, which isn't the text
    Mismatch(String),
}

/// Types `text` into the field that has the focus, after what it holds, then presses Return when `submit`. Through
/// the agent's `setText` ([`AndroidOps::set_text`]): any text, read back after. `input text` only when the agent
/// took nothing (`NotSent`) or the focus is on no text field, and only for printable ASCII; never for a password
/// field ([`is_secure`]), which the agent alone writes. An empty password field is typed into whole (ruling R21: its
/// mask can't be added to), one that holds text is refused; neither is read back. A `\n` presses Return, as on iOS:
/// what follows goes to the field that has the focus then ([`next_part`]); a password field takes none. With no field
/// focused, a password field on screen refuses `input text` (ruling R34, [`password_on_screen`]). `field_verified`:
/// whether the field was seen to hold the text (`None` when there is nothing but Return to type). The iOS daemon's
/// `type_text` and `finish_wda_type`, their words
pub(crate) async fn type_text(
    g: &mut Inner,
    text: &str,
    submit: bool,
    field_verified: &mut Option<bool>,
) -> Result<String, Failure> {
    ensure_unlocked(g).await?;
    let dev = device(g)?;
    // a text field the agent writes to; the focus elsewhere (a game, a custom view) gets `input text`, keyboard up
    let field = dev.focused_field().await.map_err(|f| Failure::preflight(f.message))?.filter(is_text_field);
    if field.is_none() && !dev.ime_shown().await.map_err(|f| Failure::preflight(f.message))? {
        return Err(Failure::preflight(ictl_l10n::tr!(
            "屏幕上没有键盘(没有输入框获得焦点),什么都没输;先点一下输入框,截图确认键盘出来了再输入",
            "No keyboard on screen (no text field has focus), nothing typed; tap a text field first and check with a screenshot that the keyboard is up"
        )));
    }
    // checked before anything is sent; only the first piece can go through `input text`
    let parts: Vec<&str> = text.split('\n').collect();
    if field.as_ref().is_some_and(is_secure) && parts.len() > 1 {
        return Err(Failure::preflight(ictl_l10n::tr!(
            "密码框里不能用 \\n，回车请用 submit",
            "No \\n in a password field; use submit to press Return"
        )));
    }
    if field.is_none() && !parts[0].is_empty() {
        if let Some(refused) = ascii_refusal(parts[0]) {
            return Err(refused);
        }
        if password_on_screen(dev).await {
            return Err(Failure::preflight(ictl_l10n::tr!(
                "屏幕上有密码框但没有获得焦点；先点一下它再输入",
                "A password field is on screen but has no focus; tap it first, then type"
            )));
        }
    }
    let typing = parts.iter().any(|p| !p.is_empty());
    *field_verified = typing.then_some(false);
    let mut all_read = true;
    let mut sent = Progress::default();
    for (i, part) in parts.iter().enumerate() {
        if i > 0 {
            dev.key(ENTER).await.map_err(|e| sent.cut_short(e))?;
            sent.returns += 1;
        }
        if part.is_empty() {
            continue;
        }
        let (target, by_agent) = if i == 0 {
            (field.clone(), send_text(dev, field.as_ref(), part).await.map_err(|e| sent.cut_short(e))?)
        } else {
            // never `input text` after a Return: what has the focus then wasn't checked (R25, R34)
            let f = next_part(dev).await.map_err(|e| sent.cut_short(e))?;
            set_field(dev, &f, part).await.map_err(|e| sent.cut_short(e))?;
            (Some(f), true)
        };
        sent.parts += 1;
        // read back in the field it went to, before Return can move the focus
        let typed = match &target {
            Some(f) if !is_secure(f) => verify_typed(dev, &f.text, part, by_agent).await,
            // a password field isn't read back; with no text field there is nothing to read
            _ => Typed::Unknown,
        };
        match typed {
            Typed::Ok => {}
            Typed::Unknown => all_read = false,
            Typed::Mismatch(now) => {
                let before = target.as_ref().map(|f| f.text.as_str());
                let more = submit || i + 1 < parts.len();
                return Err(Failure::readback(mismatch_message(before, &now, part, more)));
            }
        }
    }
    let note = if typing && !all_read && text.chars().any(|c| !c.is_control()) { unverified() } else { "" };
    if typing {
        *field_verified = Some(all_read);
    }
    if submit {
        dev.key(ENTER).await.map_err(|e| {
            if text.is_empty() {
                return e;
            }
            Failure::action(
                Delivery::Sent,
                FailureStage::Send,
                ictl_l10n::trf!("文字已输入{note},按回车失败:{e}", "Text typed{note}, pressing Return failed: {e}"),
            )
        })?;
    }
    let n = text.chars().count();
    Ok(ictl_l10n::trf!(
        "已输入 {n} 个字符{note}{}",
        "Typed {n} characters{note}{}",
        if submit { ictl_l10n::tr!(",并按了回车", " and pressed Return") } else { "" }
    ))
}

/// What of a text cut at its newlines was sent: the pieces typed and the Returns pressed
#[derive(Default)]
struct Progress {
    parts: u32,
    returns: u32,
}

impl Progress {
    /// The failure `e` of what was being sent: as it is when it was the first thing sent, else what went before was
    /// sent, nothing after it is, and what failed is said. Nothing is ever sent again
    fn cut_short(&self, e: Failure) -> Failure {
        if self.parts + self.returns == 0 {
            return e;
        }
        let (typed, returns, cause) = (self.parts, self.returns, e.message);
        Failure::action(
            Delivery::Sent,
            FailureStage::Send,
            ictl_l10n::trf!(
                "已输入 {typed} 段、按了 {returns} 次回车，其余没有发送；请截图确认，不要重复：{cause}",
                "Typed {typed} part(s) and pressed Return {returns} time(s); the rest was not sent. Check with a screenshot and don't repeat: {cause}"
            ),
        )
    }
}

/// The field a piece after a Return goes to: the one that has the focus now (Return may have moved it, as on iOS).
/// None that the agent writes to is a refusal: never `input text`
async fn next_part(dev: &mut Dev) -> Result<FocusedField, Failure> {
    match dev.focused_field().await? {
        Some(f) if is_text_field(&f) => Ok(f),
        _ => Err(Failure::preflight(ictl_l10n::tr!(
            "按回车后没有输入框获得焦点",
            "no text field has the focus after Return"
        ))),
    }
}

/// Ruling R34: whether a password field is on screen, read once. A tree that can't be read says no: typing goes
/// ahead as before
async fn password_on_screen(dev: &mut Dev) -> bool {
    dev.tree().await.is_ok_and(|t| t.elements.iter().any(|e| e.kind == SECURE))
}

/// `text` into `field` (a text field, or `None`: the focus is elsewhere). Through the agent, after what the field
/// holds; a password field only when empty, in place of it. `input text` when the agent took nothing, or there is no
/// text field: what may have landed is never sent again. A password field the agent took nothing for is refused,
/// nothing typed: never `input text` (R25). Whether the agent wrote it (`false`: `input text`, at the cursor). A
/// password field's failure never carries what the agent said: it may quote the password
async fn send_text(dev: &mut Dev, field: Option<&FocusedField>, text: &str) -> Result<bool, Failure> {
    let Some(f) = field else { return type_ascii(dev, text).await.map(|()| false) };
    match set_field(dev, f, text).await {
        Ok(()) => Ok(true),
        Err(e) if is_secure(f) => Err(e),
        Err(e) if e.action.is_some_and(|a| a.delivery == Delivery::NotSent) => {
            type_ascii(dev, text).await.map(|()| false)
        }
        Err(e) => Err(may_have_landed(e, |e| {
            ictl_l10n::trf!(
                "输入文字失败（{e}），文字可能已经输进去了；截图确认，不要直接重试",
                "Typing the text failed ({e}); the text may have gone in. Check with a screenshot before trying again"
            )
        })),
    }
}

/// `text` into the text field `f` through the agent alone: after what it holds, or a password field, only when
/// empty, in place of it. A password field's failure never carries what the agent said ([`secret_failure`])
async fn set_field(dev: &mut Dev, f: &FocusedField, text: &str) -> Result<(), Failure> {
    let secure = is_secure(f);
    if secure && !f.text.is_empty() {
        return Err(Failure::preflight(ictl_l10n::tr!(
            "密码框里已有内容，无法追加；如需重新输入请用 replace",
            "The password field already has text and can't be added to; use replace to retype it"
        )));
    }
    dev.set_text(&f.id, text, secure).await.map_err(|e| if secure { secret_failure(e) } else { e })
}

/// A password field's failure, without what the agent said (`Cannot set the element to '…'`), which may quote the
/// password. Its delivery is kept. A refusal before anything was sent (`Preflight`) is this crate's own words and is
/// kept as it is
fn secret_failure(f: Failure) -> Failure {
    if f.action.is_some_and(|a| a.stage == FailureStage::Preflight) {
        return f;
    }
    let words = match f.action {
        Some(a) if a.delivery == Delivery::NotSent => ictl_l10n::tr!(
            "没能把文字写进密码框，什么都没有输入；截图确认后再试",
            "The text couldn't be put into the password field; nothing was typed. Check with a screenshot and try again"
        ),
        _ => ictl_l10n::tr!(
            "往密码框里写文字失败，文字可能已经进去了；截图确认，不要直接重试",
            "Writing the password field failed; the text may have gone in. Check with a screenshot before trying again"
        ),
    };
    match f.action {
        Some(a) => Failure::action(a.delivery, a.stage, words),
        None => Failure::action(Delivery::Unknown, FailureStage::Reply, words),
    }
}

/// `text` with `input text`, when it can type it ([`ascii_refusal`]); anything else is refused, nothing typed
async fn type_ascii(dev: &mut Dev, text: &str) -> Result<(), Failure> {
    if let Some(refused) = ascii_refusal(text) {
        return Err(refused);
    }
    dev.input_text_ascii(text).await
}

/// Why `input text` can't type `text`, if it can't: it isn't printable ASCII, or it holds `%s`, which `input text`
/// types as a space (the words of `ictl_android::ops::check_input_text`). Nothing typed
fn ascii_refusal(text: &str) -> Option<Failure> {
    if !text.chars().all(|c| c == ' ' || c.is_ascii_graphic()) {
        return Some(Failure::preflight(ictl_l10n::tr!(
            "这个输入框不接受代理写入的文字，而这段文字不全是可打印的 ASCII；什么都没有输入",
            "This field doesn't accept text from the agent and the text isn't plain ASCII; nothing was typed"
        )));
    }
    text.contains("%s").then(|| {
        Failure::preflight(ictl_l10n::tr!(
            "`input text` 会把文字里的 %s 打成空格；什么都没有输入",
            "`input text` would type the %s in the text as a space; nothing was typed"
        ))
    })
}

/// A failed input that may have landed, in `words` with what failed, its delivery kept
fn may_have_landed(f: Failure, words: impl FnOnce(&str) -> String) -> Failure {
    let message = words(&f.message);
    match f.action {
        Some(a) => Failure::action(a.delivery, a.stage, message),
        None => Failure::action(Delivery::Unknown, FailureStage::Reply, message),
    }
}

/// Whether the agent can write to `f`: a text field, or a password field
fn is_text_field(f: &FocusedField) -> bool {
    is_secure(f) || REPLACEABLE.contains(&f.kind.as_str())
}

/// Whether `f` holds a password: its kind says so, or its `password` flag does (a class the kind table doesn't know,
/// a `TextInputEditText`, has no `SecureTextField` kind)
fn is_secure(f: &FocusedField) -> bool {
    f.kind == SECURE || f.password
}

/// The focused field read back after typing, [`TYPE_READS`] times at most: verified once it holds `text` as added
/// to what it held (`before`). The iOS daemon's `verify_typed`, its judgments. `by_agent`: `setText` wrote
/// `before` + `text` whole, so a field that didn't change didn't take it (no selection can have been typed over)
async fn verify_typed(dev: &mut Dev, before: &str, text: &str, by_agent: bool) -> Typed {
    let mut now = String::new();
    for attempt in 0..TYPE_READS {
        if attempt > 0 {
            tokio::time::sleep(READBACK_EVERY).await;
        }
        now = match dev.focused_field().await {
            Ok(Some(f)) if REPLACEABLE.contains(&f.kind.as_str()) => f.text,
            _ => return Typed::Unknown,
        };
        // `setText` adds at the end, `input text` at the cursor: either way `text` is put in what was there
        if newly_typed(before, &now, text) {
            return Typed::Ok;
        }
        if typed_but_whitespace(before, &now, text) {
            // the visible text arrived, but the field can't confirm the whitespace it was sent with
            return Typed::Unknown;
        }
        if now.contains(text) && ((now == before && !by_agent) || !now.starts_with(before)) {
            // a selection replaced can't be told apart from the text having been there (iOS)
            return Typed::Unknown;
        }
    }
    Typed::Mismatch(now)
}

/// Whether `now` is `before` with `text` put in somewhere (phone numbers may gain display spaces). Copy of the iOS
/// daemon's `newly_typed` (`ictl-daemon/src/tools/input/text.rs`)
fn newly_typed(before: &str, now: &str, text: &str) -> bool {
    fn inserted(before: &str, now: &str, text: &str) -> bool {
        if text.is_empty() || now.len().checked_sub(before.len()) != Some(text.len()) {
            return false;
        }
        now.match_indices(text)
            .any(|(i, _)| before.get(..i) == Some(&now[..i]) && before.get(i..) == Some(&now[i + text.len()..]))
    }
    if text.bytes().all(|b| b.is_ascii_digit()) {
        let digits = |s: &str| s.split_whitespace().collect::<String>();
        inserted(&digits(before), &digits(now), text)
    } else {
        inserted(before, now, text)
    }
}

/// The text arrived, but not the whitespace it was sent with: [`newly_typed`] with all whitespace left out. Copy of
/// the iOS daemon's `typed_but_whitespace`
fn typed_but_whitespace(before: &str, now: &str, text: &str) -> bool {
    let text = bare(text);
    !text.is_empty() && newly_typed(&bare(before), &bare(now), &text)
}

/// `s` without its whitespace
fn bare(s: &str) -> String {
    s.chars().filter(|c| !c.is_whitespace()).collect()
}

/// A field that doesn't hold what was typed, without claiming `now` fails to match `text` when the field held text
/// before. Copy of the iOS daemon's `mismatch_message`, its words
fn mismatch_message(before: Option<&str>, now: &str, text: &str, submit: bool) -> String {
    let n = text.chars().count();
    let not_submitted = if submit { ictl_l10n::tr!(",没有按回车", ", Return not pressed") } else { "" };
    match before.filter(|b| !b.is_empty()) {
        Some(old) => ictl_l10n::trf!(
            "输入了 {n} 个字符,但输入框从「{old}」变成了「{now}」,不是在原内容里追加「{text}」(可能是替换了选中内容,或 App 吞掉了部分字符){not_submitted};截图确认后再处理",
            "Typed {n} characters, but the field changed from “{old}” to “{now}” instead of adding “{text}” (a selection may have been replaced, or the app may have swallowed some characters){not_submitted}; check with a screenshot before going on"
        ),
        None => ictl_l10n::trf!(
            "输入了 {n} 个字符,但输入框里现在是「{now}」,和要输入的「{text}」对不上(App 可能吞掉了部分字符){not_submitted};截图确认后再处理",
            "Typed {n} characters, but the field now contains “{now}”, which doesn't match “{text}” (the app may have swallowed some characters){not_submitted}; check with a screenshot before going on"
        ),
    }
}

/// Replaces the text of the focused field (empty `text` empties it) with the agent's `setText`, reads it back up to
/// [`READBACK_TRIES`] times, and presses Return only once it holds exactly `text`, or, when `text` has a newline, holds
/// it but for its whitespace (a single-line field doesn't keep a newline): unverified, said so. A field that already
/// holds it is sent nothing (`Delivery::NotSent` unless Return is pressed). A password field is written without being
/// read back ([`replace_secure`]). Returns the text, the delivery, and whether the field was seen to hold `text`. The
/// iOS daemon's `wda_replace`, its words, without the repair of dropped keys: `setText` writes the whole text
pub(crate) async fn replace_text(g: &mut Inner, text: &str, submit: bool) -> Result<(String, Delivery, bool), Failure> {
    ensure_unlocked(g).await?;
    let dev = device(g)?;
    let field = match dev.focused_field().await.map_err(|f| Failure::preflight(f.message))? {
        Some(f) if is_secure(&f) => return replace_secure(dev, &f, text, submit).await,
        Some(f) if REPLACEABLE.contains(&f.kind.as_str()) => f,
        Some(f) => {
            return Err(Failure::preflight(ictl_l10n::trf!(
                "获得焦点的是 {}，不是普通输入框，没有替换",
                "The focused element is a {}, not a text field; nothing was replaced",
                f.kind
            )));
        }
        None if !dev.ime_shown().await.map_err(|f| Failure::preflight(f.message))? => {
            return Err(Failure::preflight(ictl_l10n::tr!(
                "屏幕上没有键盘，先点一下要替换的输入框",
                "No keyboard on screen; tap the field you want to replace first"
            )));
        }
        None => {
            return Err(Failure::preflight(ictl_l10n::tr!(
                "无法确认当前聚焦的是可读的普通输入框，没有替换文字",
                "Couldn't identify a readable focused text field; no text was replaced"
            )));
        }
    };
    let old = field.text.as_str();
    let not_submitted = if submit { ictl_l10n::tr!("，没有按回车", ", Return not pressed") } else { "" };
    let mut note = "";
    if old != text {
        dev.set_text(&field.id, text, true).await.map_err(|e| {
            if e.action.is_some_and(|a| a.delivery == Delivery::NotSent) {
                return e;
            }
            may_have_landed(e, |e| {
                ictl_l10n::trf!(
                    "替换文字失败（{e}）{not_submitted}；输入框可能已经改了，截图确认",
                    "Replacing the text failed ({e}){not_submitted}; the field may have changed, check with a screenshot"
                )
            })
        })?;
        let gone = if old.is_empty() {
            ictl_l10n::tr!("输入框原本是空的", "the field was empty")
        } else {
            ictl_l10n::tr!("原来的文字已经删掉了", "the old text is gone")
        };
        let mut now = String::new();
        for attempt in 0..READBACK_TRIES {
            if attempt > 0 {
                tokio::time::sleep(READBACK_EVERY).await;
            }
            now = match dev.focused_field().await {
                Ok(Some(f)) => f.text,
                Ok(None) => {
                    let e = ictl_l10n::tr!("没有元素获得焦点", "no element has the focus");
                    return Err(unread(gone, e, not_submitted));
                }
                Err(e) => return Err(unread(gone, &e.message, not_submitted)),
            };
            if now == text {
                break;
            }
        }
        if now != text && text.contains('\n') && bare(&now) == bare(text) {
            note = unverified();
        } else if now != text {
            return Err(Failure::readback(ictl_l10n::trf!(
                "{gone}，但输入框里现在是「{now}」，和要替换成的「{text}」对不上{not_submitted}；截图确认后再处理",
                "{gone}, but the field now holds “{now}”, which doesn't match “{text}”{not_submitted}; check with a screenshot before going on"
            )));
        }
    }
    if submit {
        dev.key(ENTER).await.map_err(|e| {
            let message = ictl_l10n::trf!(
                "已替换为「{text}」，按回车失败：{e}",
                "Replaced the field with “{text}”, pressing Return failed: {e}"
            );
            match e.action {
                Some(a) if old == text => Failure::action(a.delivery, a.stage, message),
                _ => Failure::action(Delivery::Sent, FailureStage::Send, message),
            }
        })?;
    }
    let delivery = if old != text || submit { Delivery::Sent } else { Delivery::NotSent };
    Ok((replaced(text, submit, note), delivery, note.is_empty()))
}

/// Ruling R22: a password field replaced. The agent's `setText` writes the whole text, so the old one (which reads as
/// its mask) isn't needed; the field can't be read back, so nothing is checked and the answer says so. Return right
/// after the write. The password is never echoed in the answer
async fn replace_secure(
    dev: &mut Dev,
    field: &FocusedField,
    text: &str,
    submit: bool,
) -> Result<(String, Delivery, bool), Failure> {
    let not_submitted = if submit { ictl_l10n::tr!("，没有按回车", ", Return not pressed") } else { "" };
    // what the agent says may quote the password: never passed on
    dev.set_text(&field.id, text, true).await.map_err(|e| match e.action {
        Some(a) if a.delivery == Delivery::NotSent => Failure::action(
            a.delivery,
            a.stage,
            ictl_l10n::tr!(
                "没能替换密码框里的文字，什么都没有改；截图确认后再试",
                "The password field couldn't be replaced; nothing was changed. Check with a screenshot and try again"
            ),
        ),
        _ => may_have_landed(e, |_| {
            ictl_l10n::trf!(
                "替换密码框里的文字失败{not_submitted}；输入框可能已经改了，截图确认",
                "Replacing the password field's text failed{not_submitted}; the field may have changed, check with a screenshot"
            )
        }),
    })?;
    let note = unverified();
    if submit {
        let n = text.chars().count();
        dev.key(ENTER).await.map_err(|e| {
            Failure::action(
                Delivery::Sent,
                FailureStage::Send,
                ictl_l10n::trf!(
                    "已替换为 {n} 个字符{note}，按回车失败：{e}",
                    "Replaced the field with {n} characters{note}, pressing Return failed: {e}"
                ),
            )
        })?;
    }
    Ok((replaced(text, submit, note), Delivery::Sent, false))
}

/// What an answer says when the field couldn't be checked (the iOS daemon's words)
fn unverified() -> &'static str {
    ictl_l10n::tr!("(无法读回输入框，请查看屏幕确认)", " (field contents could not be verified; inspect the screen)")
}

/// The field couldn't be read back after a replacement (iOS words)
fn unread(gone: &str, e: &str, not_submitted: &str) -> Failure {
    Failure::readback(ictl_l10n::trf!(
        "{gone}，替换后读不回输入框（{e}）{not_submitted}；截图确认",
        "{gone}, and the field couldn't be read back after the replacement ({e}){not_submitted}; check with a screenshot"
    ))
}

/// What a replacement that went through says. Copy of the iOS daemon's `replaced`, its words
fn replaced(text: &str, submit: bool, note: &str) -> String {
    let n = text.chars().count();
    match (n, submit) {
        (0, true) => ictl_l10n::trf!("已清空输入框{note}，并按了回车", "Emptied the field{note} and pressed Return"),
        (0, false) => ictl_l10n::trf!("已清空输入框{note}", "Emptied the field{note}"),
        (_, true) => ictl_l10n::trf!(
            "已替换为 {n} 个字符{note}，并按了回车",
            "Replaced the field with {n} characters{note} and pressed Return"
        ),
        (_, false) => ictl_l10n::trf!("已替换为 {n} 个字符{note}", "Replaced the field with {n} characters{note}"),
    }
}
