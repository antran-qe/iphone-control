//! Typing and replacing text through the request pipeline against a scripted device
//! ([`ictl_android::fake::FakeDevice`]): the agent's `setText` first, `input text` only when the agent took nothing, a
//! field read back before Return

use ictl_android::ops::{AndroidOps as _, FocusedField};
use ictl_behavior::fake::{Method, tree_of};
use ictl_behavior::{Failure, LockCheck};
use ictl_protocol::{ActionFailure, Delivery, FailureStage, Outcome, Request, Response};
use ictl_ui::Tree;

use crate::core::CallCtx;
use crate::dispatch::tests::{PREFLIGHT, Rig, SCREEN, device, error, rig};

/// The iOS daemon's words (`ictl-daemon/src/tools/input/text.rs` `type_text`, #32)
const NO_KEYBOARD: &str = "No keyboard on screen (no text field has focus), nothing typed; tap a text field first and check with a screenshot that the keyboard is up";
const NOT_ASCII: &str =
    "This field doesn't accept text from the agent and the text isn't plain ASCII; nothing was typed";
/// The iOS daemon's words (`finish_wda_type`)
const UNVERIFIED: &str = " (field contents could not be verified; inspect the screen)";
const PASSWORD_HOLDS_TEXT: &str = "The password field already has text and can't be added to; use replace to retype it";
const ENTER: &str = "key(66)";
const SECURE: &str = "SecureTextField";
const SENT: Option<ActionFailure> = Some(ActionFailure { delivery: Delivery::Sent, stage: FailureStage::Send });
const READBACK: Option<ActionFailure> = Some(ActionFailure { delivery: Delivery::Sent, stage: FailureStage::Readback });

fn field(kind: &str, text: &str) -> Option<FocusedField> {
    Some(FocusedField { id: "f1".into(), kind: kind.into(), text: text.into(), password: kind == "SecureTextField" })
}

fn type_text(text: &str, submit: bool) -> Request {
    Request::TypeText { text: text.into(), submit }
}

fn replace(text: &str, submit: bool) -> Request {
    Request::ReplaceText { text: text.into(), submit }
}

async fn calls(r: &Rig, method: Method) -> usize {
    r.d.inner.lock().await.surface().expect("a device").fake().surface().calls(method)
}

async fn call(r: &Rig, req: Request) -> Response {
    r.call(req, CallCtx::default()).await
}

/// The text of an answer that went through, and its outcome
fn done(r: Response) -> (String, Outcome) {
    match r {
        Response::Text { text, outcome, .. } => (text, outcome.expect("an outcome")),
        other => panic!("not a text: {other:?}"),
    }
}

#[tokio::test]
async fn no_focus_no_keyboard_types_nothing() {
    let r = rig(device().with_focused([None]).with_ime([false])).await;
    let (message, failure) = error(call(&r, type_text("hello", true)).await);
    assert_eq!((message.as_str(), failure), (NO_KEYBOARD, PREFLIGHT));
    assert!(r.ops().await.is_empty(), "nothing sent");
}

#[tokio::test(start_paused = true)]
async fn locked_with_passcode_types_nothing() {
    let locked = LockCheck { locked: true, uncertain: false };
    let r = rig(device().with_surface(|s| s.with_locks([locked])).with_focused([field("TextField", "")])).await;
    let (message, failure) = error(call(&r, type_text("hello", false)).await);
    assert!(message.starts_with("The phone is locked with a passcode"), "{message}");
    assert_eq!(failure, PREFLIGHT);
    assert!(!r.ops().await.iter().any(|op| op.starts_with("set_text")), "{:?}", r.ops().await);
}

#[tokio::test(start_paused = true)]
async fn unicode_goes_through_set_text() {
    let r = rig(device().with_focused([field("TextField", "Hi "), field("TextField", "Hi Xin chào")])).await;
    let (text, outcome) = done(call(&r, type_text("Xin chào", true)).await);
    assert_eq!(text, "Typed 8 characters and pressed Return");
    assert_eq!(outcome.field_verified, Some(true));
    assert_eq!(r.ops().await, [r#"set_text(f1, "Xin chào", false)"#, ENTER]);
}

/// The field read back the first time doesn't hold the text yet: read again, 300 ms later
#[tokio::test(start_paused = true)]
async fn a_slow_field_is_read_twice() {
    let r =
        rig(device().with_focused([field("TextField", ""), field("TextField", ""), field("TextField", "abc")])).await;
    let (text, outcome) = done(call(&r, type_text("abc", false)).await);
    assert_eq!((text.as_str(), outcome.field_verified), ("Typed 3 characters", Some(true)));
}

#[tokio::test(start_paused = true)]
async fn ascii_fallback_only_when_agent_refused_before_sending() {
    let refused = Failure::action(Delivery::NotSent, FailureStage::Connect, "the agent is gone");
    let r = rig(device()
        .with_focused([field("TextField", "x"), field("TextField", "xhello")])
        .fail_op("set_text", refused))
    .await;
    let (text, outcome) = done(call(&r, type_text("hello", false)).await);
    assert_eq!((text.as_str(), outcome.field_verified), ("Typed 5 characters", Some(true)));
    assert_eq!(r.ops().await, [r#"set_text(f1, "hello", false)"#, r#"input_text_ascii("hello")"#]);

    // the keyboard is up but no element has the focus (a game, a custom view): `input text` at once
    let r = rig(device().with_focused([None]).with_ime([true])).await;
    let (text, outcome) = done(call(&r, type_text("hello", false)).await);
    assert_eq!(text, format!("Typed 5 characters{UNVERIFIED}"));
    assert_eq!(outcome.field_verified, Some(false));
    assert_eq!(r.ops().await, [r#"input_text_ascii("hello")"#]);
}

/// Review focus 1: a `setText` that may have landed is never typed again another way
#[tokio::test]
async fn sent_set_text_is_not_retyped() {
    for delivery in [Delivery::Sent, Delivery::Unknown] {
        let lost = Failure::action(delivery, FailureStage::Reply, "HTTP 400: Cannot set the element");
        let r = rig(device().with_focused([field("TextField", "")]).fail_op("set_text", lost)).await;
        let (message, failure) = error(call(&r, type_text("hello", true)).await);
        assert_eq!(failure, Some(ActionFailure { delivery, stage: FailureStage::Reply }));
        assert_eq!(
            message,
            "Typing the text failed (HTTP 400: Cannot set the element); the text may have gone in. Check with a screenshot before trying again"
        );
        assert_eq!(r.ops().await, [r#"set_text(f1, "hello", false)"#], "no input text, no Return");
    }
}

#[tokio::test]
async fn non_ascii_without_set_text_is_refused() {
    let refused = Failure::preflight("Cannot read what the field holds, nothing was typed: gone");
    let r = rig(device().with_focused([field("TextField", "")]).fail_op("set_text", refused)).await;
    let (message, failure) = error(call(&r, type_text("Xin chào", false)).await);
    assert_eq!((message.as_str(), failure), (NOT_ASCII, PREFLIGHT));
    assert_eq!(r.ops().await, [r#"set_text(f1, "Xin chào", false)"#]);

    let r = rig(device().with_focused([None]).with_ime([true])).await;
    let (message, failure) = error(call(&r, type_text("Xin chào", false)).await);
    assert_eq!((message.as_str(), failure), (NOT_ASCII, PREFLIGHT));
    assert!(r.ops().await.is_empty());
}

/// Ruling R21: an empty password field is typed into whole (its mask can't be added to); one that holds text is
/// refused. Neither is read back
#[tokio::test]
async fn secure_field_not_read_back() {
    let r = rig(device().with_focused([field("SecureTextField", "")])).await;
    let (text, outcome) = done(call(&r, type_text("s3cret", true)).await);
    assert_eq!(text, format!("Typed 6 characters{UNVERIFIED} and pressed Return"));
    assert_eq!(outcome.field_verified, Some(false));
    assert_eq!(r.ops().await, [r#"set_text(f1, "s3cret", true)"#, ENTER]);

    let r = rig(device().with_focused([field("SecureTextField", "•••")])).await;
    let (message, failure) = error(call(&r, type_text("s3cret", false)).await);
    assert_eq!((message.as_str(), failure), (PASSWORD_HOLDS_TEXT, PREFLIGHT));
    assert!(r.ops().await.is_empty());
}

#[tokio::test(start_paused = true)]
async fn submit_failure_after_typing_is_sent() {
    let lost = Failure::action(Delivery::Unknown, FailureStage::Reply, "agent went away");
    let r =
        rig(device().with_focused([field("TextField", ""), field("TextField", "hello")]).fail_op("key", lost)).await;
    let (message, failure) = error(call(&r, type_text("hello", true)).await);
    assert_eq!((message.as_str(), failure), ("Text typed, pressing Return failed: agent went away", SENT));
    assert_eq!(r.ops().await, [r#"set_text(f1, "hello", false)"#, ENTER]);
}

/// The field reads otherwise twice: a readback failure (iOS words), and no Return
#[tokio::test(start_paused = true)]
async fn a_field_that_reads_otherwise_is_a_readback_failure() {
    let r = rig(device().with_focused([field("TextField", ""), field("TextField", "hel")])).await;
    let (message, failure) = error(call(&r, type_text("hello", true)).await);
    assert_eq!(
        message,
        "Typed 5 characters, but the field now contains “hel”, which doesn't match “hello” (the app may have swallowed some characters), Return not pressed; check with a screenshot before going on"
    );
    assert_eq!(failure, READBACK);
    assert_eq!(r.ops().await, [r#"set_text(f1, "hello", false)"#], "no Return");
}

/// Nothing to type: only Return, and the keyboard still has to be up
#[tokio::test]
async fn empty_text_presses_return_only() {
    let r = rig(device().with_focused([field("TextField", "wifi")])).await;
    let (text, outcome) = done(call(&r, type_text("", true)).await);
    assert_eq!((text.as_str(), outcome.field_verified), ("Typed 0 characters and pressed Return", None));
    assert_eq!(r.ops().await, [ENTER]);
}

#[tokio::test(start_paused = true)]
async fn replace_reads_back_before_return() {
    let r = rig(device().with_focused([
        field("TextField", "old"),
        field("TextField", "old"),
        field("TextField", "new text"),
    ]))
    .await;
    let (text, outcome) = done(call(&r, replace("new text", true)).await);
    assert_eq!(text, "Replaced the field with 8 characters and pressed Return");
    assert_eq!((outcome.field_verified, outcome.delivery), (Some(true), Some(Delivery::Sent)));
    assert_eq!(r.ops().await, [r#"set_text(f1, "new text", true)"#, ENTER]);

    // never reads as the text: no Return
    let r = rig(device().with_focused([field("TextField", "old")])).await;
    let (message, failure) = error(call(&r, replace("new", true)).await);
    assert_eq!(
        message,
        "the old text is gone, but the field now holds “old”, which doesn't match “new”, Return not pressed; check with a screenshot before going on"
    );
    assert_eq!(failure, READBACK);
    assert_eq!(r.ops().await, [r#"set_text(f1, "new", true)"#]);
}

/// The field already holds the text: nothing is sent, and the answer says so
#[tokio::test]
async fn replace_with_the_same_text_sends_nothing() {
    let r = rig(device().with_focused([field("TextField", "same")])).await;
    let (text, outcome) = done(call(&r, replace("same", false)).await);
    assert_eq!(text, "Replaced the field with 4 characters");
    assert_eq!((outcome.field_verified, outcome.delivery), (Some(true), Some(Delivery::NotSent)));
    assert!(r.ops().await.is_empty());

    let r = rig(device().with_focused([field("TextField", "x"), field("TextField", "")])).await;
    let (text, _) = done(call(&r, replace("", false)).await);
    assert_eq!(text, "Emptied the field");
}

#[tokio::test]
async fn replace_refuses_what_is_not_a_text_field() {
    let r = rig(device().with_focused([field("Button", "OK")])).await;
    let (message, failure) = error(call(&r, replace("x", false)).await);
    assert_eq!(
        (message.as_str(), failure),
        ("The focused element is a Button, not a text field; nothing was replaced", PREFLIGHT)
    );

    let r = rig(device().with_focused([None]).with_ime([false])).await;
    let (message, failure) = error(call(&r, replace("x", false)).await);
    assert_eq!(
        (message.as_str(), failure),
        ("No keyboard on screen; tap the field you want to replace first", PREFLIGHT)
    );
    assert!(r.ops().await.is_empty());
}

/// Whether the device's focused field was read only once: the next read gives the marker queued after the first
async fn read_once(r: &Rig) -> bool {
    let mut g = r.d.inner.lock().await;
    let next = g.surface().expect("a device").fake().focused_field().await.unwrap();
    next.is_some_and(|f| f.id == "marker")
}

fn marker() -> Option<FocusedField> {
    Some(FocusedField { id: "marker".into(), kind: "TextField".into(), text: String::new(), password: false })
}

/// Ruling R22: a password field (which reads as its mask) is replaced whole, and never read back
#[tokio::test]
async fn secure_replace_writes_without_readback() {
    let r = rig(device().with_focused([field("SecureTextField", "•••"), marker()])).await;
    let (text, outcome) = done(call(&r, replace("s3cret", false)).await);
    assert_eq!(text, format!("Replaced the field with 6 characters{UNVERIFIED}"));
    assert_eq!((outcome.field_verified, outcome.delivery), (Some(false), Some(Delivery::Sent)));
    assert_eq!(r.ops().await, [r#"set_text(f1, "s3cret", true)"#]);
    assert!(read_once(&r).await, "no element read after the write");
}

#[tokio::test]
async fn secure_replace_submit_presses_return() {
    let r = rig(device().with_focused([field("SecureTextField", ""), marker()])).await;
    let (text, outcome) = done(call(&r, replace("s3cret", true)).await);
    assert_eq!(text, format!("Replaced the field with 6 characters{UNVERIFIED} and pressed Return"));
    assert_eq!((outcome.field_verified, outcome.delivery), (Some(false), Some(Delivery::Sent)));
    assert_eq!(r.ops().await, [r#"set_text(f1, "s3cret", true)"#, ENTER]);
    assert!(read_once(&r).await, "no element read after the write");

    // Return that fails after the write: sent, and the password isn't in the answer
    let lost = Failure::action(Delivery::Unknown, FailureStage::Reply, "agent went away");
    let r = rig(device().with_focused([field("SecureTextField", "")]).fail_op("key", lost)).await;
    let (message, failure) = error(call(&r, replace("s3cret", true)).await);
    assert_eq!(
        (message.as_str(), failure),
        (
            "Replaced the field with 6 characters (field contents could not be verified; inspect the screen), pressing Return failed: agent went away",
            SENT
        )
    );
}

/// A replacement that may have landed is never sent again, and the answer says to look
#[tokio::test]
async fn replace_failure_keeps_its_delivery() {
    let lost = Failure::action(Delivery::Unknown, FailureStage::Reply, "HTTP 500");
    let r = rig(device().with_focused([field("TextField", "old")]).fail_op("set_text", lost)).await;
    let (message, failure) = error(call(&r, replace("new", true)).await);
    assert_eq!(failure, Some(ActionFailure { delivery: Delivery::Unknown, stage: FailureStage::Reply }));
    assert_eq!(
        message,
        "Replacing the text failed (HTTP 500), Return not pressed; the field may have changed, check with a screenshot"
    );
    assert_eq!(r.ops().await, [r#"set_text(f1, "new", true)"#]);
}

/// What the agent answers to a failed `setText` quotes the text (appium-uiautomator2-server's `SendKeysToElement`)
const ECHOING: &str =
    "UiAutomator2 answered 500: Cannot set the element to 's3cret'. Did you interact with the correct element?";

/// Review D9 #1: a password field's failure never passes on what the agent or the shell said, which quotes the
/// password; its delivery is kept
#[tokio::test]
async fn a_password_is_never_echoed_from_an_agent_error() {
    let unknown = || Failure::action(Delivery::Unknown, FailureStage::Reply, ECHOING);
    let landed = Some(ActionFailure { delivery: Delivery::Unknown, stage: FailureStage::Reply });

    // R21: typing into an empty password field
    let r = rig(device().with_focused([field("SecureTextField", "")]).fail_op("set_text", unknown())).await;
    let (message, failure) = error(call(&r, type_text("s3cret", true)).await);
    assert!(!message.contains("s3cret"), "{message}");
    assert_eq!(
        (message.as_str(), failure),
        (
            "Writing the password field failed; the text may have gone in. Check with a screenshot before trying again",
            landed
        )
    );
    assert_eq!(r.ops().await, [r#"set_text(f1, "s3cret", true)"#], "not typed again, no Return");

    // R22: replacing a password field
    let r = rig(device().with_focused([field("SecureTextField", "•••")]).fail_op("set_text", unknown())).await;
    let (message, failure) = error(call(&r, replace("s3cret", true)).await);
    assert!(!message.contains("s3cret"), "{message}");
    assert_eq!(
        (message.as_str(), failure),
        (
            "Replacing the password field's text failed, Return not pressed; the field may have changed, check with a screenshot",
            landed
        )
    );

    // the agent took nothing: said without its words, and nothing typed another way
    let gone = Failure::action(Delivery::NotSent, FailureStage::Connect, ECHOING);
    let r = rig(device().with_focused([field("SecureTextField", "")]).fail_op("set_text", gone)).await;
    let (message, failure) = error(call(&r, type_text("s3cret", false)).await);
    assert!(!message.contains("s3cret"), "{message}");
    assert_eq!(failure, Some(ActionFailure { delivery: Delivery::NotSent, stage: FailureStage::Connect }));
    assert_eq!(r.ops().await, [r#"set_text(f1, "s3cret", true)"#]);

    // replacing, the agent took nothing: said without its words
    let gone = Failure::action(Delivery::NotSent, FailureStage::Connect, ECHOING);
    let r = rig(device().with_focused([field("SecureTextField", "")]).fail_op("set_text", gone)).await;
    let (message, failure) = error(call(&r, replace("s3cret", false)).await);
    assert!(!message.contains("s3cret"), "{message}");
    assert_eq!(failure, Some(ActionFailure { delivery: Delivery::NotSent, stage: FailureStage::Connect }));
}

/// Ruling R25: a password never goes through `input text`, whose command line any process on the device can read.
/// The agent taking nothing is a refusal, nothing typed another way; Return isn't pressed
#[tokio::test]
async fn a_password_never_goes_through_input_text() {
    let gone = || Failure::action(Delivery::NotSent, FailureStage::Connect, "the agent is gone");
    // a password field, and a field of a class the kind table doesn't know (`TextInputEditText`) whose `password`
    // flag is set
    let flagged = Some(FocusedField { id: "f1".into(), kind: "Other".into(), text: String::new(), password: true });
    for f in [field("SecureTextField", ""), flagged.clone()] {
        let r = rig(device().with_focused([f.clone()]).fail_op("set_text", gone())).await;
        let (message, failure) = error(call(&r, type_text("s3cret", true)).await);
        assert_eq!(
            (message.as_str(), failure),
            (
                "The text couldn't be put into the password field; nothing was typed. Check with a screenshot and try \
                 again",
                Some(ActionFailure { delivery: Delivery::NotSent, stage: FailureStage::Connect })
            ),
            "{f:?}"
        );
        assert_eq!(r.ops().await, [r#"set_text(f1, "s3cret", true)"#], "{f:?}: no input text, no Return");
    }

    // the flagged field is a password field: written whole by the agent, not read back
    let r = rig(device().with_focused([flagged.clone()])).await;
    let (text, outcome) = done(call(&r, type_text("s3cret", false)).await);
    assert_eq!(text, format!("Typed 6 characters{UNVERIFIED}"));
    assert_eq!(outcome.field_verified, Some(false));
    assert_eq!(r.ops().await, [r#"set_text(f1, "s3cret", true)"#]);
    // and replaced as one (R22), not refused as "not a text field"
    let r = rig(device().with_focused([flagged])).await;
    let (text, _) = done(call(&r, replace("s3cret", false)).await);
    assert_eq!(text, format!("Replaced the field with 6 characters{UNVERIFIED}"));
    assert_eq!(r.ops().await, [r#"set_text(f1, "s3cret", true)"#]);
}

/// Review D9 #2 (R24): a field that didn't change isn't verified, even when it already ends with the text: the
/// agent wrote what it held plus the text, so nothing went in. No Return
#[tokio::test(start_paused = true)]
async fn an_unchanged_field_is_not_verified() {
    for (before, typed) in [("12345", "5"), ("a b", "ab")] {
        let r = rig(device().with_focused([field("TextField", before)])).await;
        let (message, failure) = error(call(&r, type_text(typed, true)).await);
        assert_eq!(failure, READBACK, "{message}");
        assert!(message.contains("Return not pressed"), "{message}");
        assert_eq!(r.ops().await, [format!("set_text(f1, {typed:?}, false)")], "no Return");
    }
}

/// Typing "\n" presses Return, as on iOS (`ictl-daemon/src/tools/input/text.rs`): the text is cut at its newlines,
/// each piece typed into the field that has the focus then and read back there, Return pressed between two
#[tokio::test(start_paused = true)]
async fn newline_in_text_presses_enter_between_parts() {
    let r = rig(device().with_focused([
        field("TextView", ""),
        field("TextView", "a"),
        field("TextView", "a\n"),
        field("TextView", "a\nb"),
    ]))
    .await;
    let (text, outcome) = done(call(&r, type_text("a\nb", false)).await);
    assert_eq!((text.as_str(), outcome.field_verified), ("Typed 3 characters", Some(true)));
    assert_eq!(r.ops().await, [r#"set_text(f1, "a", false)"#, ENTER, r#"set_text(f1, "b", false)"#]);
}

/// The piece before the newline is read back before Return: a single-line field is verified
#[tokio::test(start_paused = true)]
async fn trailing_newline_presses_return() {
    let r = rig(device().with_focused([field("TextField", ""), field("TextField", "hello")])).await;
    let (text, outcome) = done(call(&r, type_text("hello\n", false)).await);
    assert_eq!((text.as_str(), outcome.field_verified), ("Typed 6 characters", Some(true)));
    assert_eq!(r.ops().await, [r#"set_text(f1, "hello", false)"#, ENTER]);

    // nothing but a newline: Return alone, nothing to read back
    let r = rig(device().with_focused([field("TextField", "wifi")])).await;
    let (text, outcome) = done(call(&r, type_text("\n", false)).await);
    assert_eq!((text.as_str(), outcome.field_verified), ("Typed 1 characters", None));
    assert_eq!(r.ops().await, [ENTER]);
}

#[tokio::test(start_paused = true)]
async fn submit_and_a_trailing_newline_press_return_twice() {
    let r = rig(device().with_focused([field("TextField", ""), field("TextField", "hello")])).await;
    let (text, _) = done(call(&r, type_text("hello\n", true)).await);
    assert_eq!(text, "Typed 6 characters and pressed Return");
    assert_eq!(r.ops().await, [r#"set_text(f1, "hello", false)"#, ENTER, ENTER]);
}

/// Never resend: the first piece that fails stops the rest, and none is sent twice. From the second piece on, what
/// went before was sent, and what failed is said; the first keeps its own delivery
#[tokio::test(start_paused = true)]
async fn a_failed_part_stops_the_rest_and_is_never_resent() {
    // the first piece goes through `input text` (the agent took nothing), the second's `setText` may have landed
    let refused = Failure::action(Delivery::NotSent, FailureStage::Connect, "the agent is gone");
    let lost = Failure::action(Delivery::Unknown, FailureStage::Reply, "HTTP 500");
    let r = rig(device()
        .with_focused([field("TextView", ""), field("TextView", "a"), field("TextView", "a\n")])
        .fail_op("set_text", refused)
        .fail_op("set_text", lost))
    .await;
    let (message, failure) = error(call(&r, type_text("a\nb\nc", true)).await);
    assert_eq!(
        (message.as_str(), failure),
        (
            "Typed 1 part(s) and pressed Return 1 time(s); the rest was not sent. Check with a screenshot and don't \
             repeat: HTTP 500",
            SENT
        )
    );
    assert_eq!(
        r.ops().await,
        [r#"set_text(f1, "a", false)"#, r#"input_text_ascii("a")"#, ENTER, r#"set_text(f1, "b", false)"#],
        "nothing after the failure, nothing again"
    );

    // the Return between the pieces fails: what was typed is said, nothing more is sent
    let lost = Failure::action(Delivery::Unknown, FailureStage::Reply, "agent went away");
    let r = rig(device().with_focused([field("TextView", ""), field("TextView", "a")]).fail_op("key", lost)).await;
    let (message, failure) = error(call(&r, type_text("a\nb", true)).await);
    assert_eq!(
        (message.as_str(), failure),
        (
            "Typed 1 part(s) and pressed Return 0 time(s); the rest was not sent. Check with a screenshot and don't \
             repeat: agent went away",
            SENT
        )
    );
    assert_eq!(r.ops().await, [r#"set_text(f1, "a", false)"#, ENTER]);

    // the first piece fails: its own delivery and words
    let lost = Failure::action(Delivery::Unknown, FailureStage::Reply, "HTTP 500");
    let r = rig(device().with_focused([field("TextView", "")]).fail_op("set_text", lost)).await;
    let (message, failure) = error(call(&r, type_text("a\nb", false)).await);
    assert_eq!(failure, Some(ActionFailure { delivery: Delivery::Unknown, stage: FailureStage::Reply }));
    assert!(message.starts_with("Typing the text failed (HTTP 500)"), "{message}");
    assert_eq!(r.ops().await, [r#"set_text(f1, "a", false)"#]);
}

/// A leading newline: Return is the first thing sent, and its failure is said as it is, with its own delivery
#[tokio::test]
async fn a_leading_newline_whose_return_fails_keeps_its_own_failure() {
    let lost = Failure::action(Delivery::Unknown, FailureStage::Reply, "agent went away");
    let r = rig(device().with_focused([field("TextField", "")]).fail_op("key", lost)).await;
    let (message, failure) = error(call(&r, type_text("\nabc", false)).await);
    assert_eq!(
        (message.as_str(), failure),
        ("agent went away", Some(ActionFailure { delivery: Delivery::Unknown, stage: FailureStage::Reply }))
    );
    assert_eq!(r.ops().await, [ENTER]);
}

fn password_field(id: &str) -> Option<FocusedField> {
    Some(FocusedField { id: id.into(), kind: "SecureTextField".into(), text: String::new(), password: true })
}

/// Review 1: Return moved the focus (a username's "next" to the password): the piece after it goes to the field that
/// has the focus now, through the agent, never `input text` (R25); a password field isn't read back
#[tokio::test(start_paused = true)]
async fn a_part_after_return_goes_to_the_field_focused_then() {
    let r =
        rig(device().with_focused([field("TextField", ""), field("TextField", "alice"), password_field("f2")])).await;
    let (text, outcome) = done(call(&r, type_text("alice\nhunter2", false)).await);
    assert_eq!((text, outcome.field_verified), (format!("Typed 13 characters{UNVERIFIED}"), Some(false)));
    assert_eq!(r.ops().await, [r#"set_text(f1, "alice", false)"#, ENTER, r#"set_text(f2, "hunter2", true)"#]);
}

/// Review 1: no text field has the focus after Return: the rest isn't sent, and never through `input text`
#[tokio::test(start_paused = true)]
async fn no_field_after_return_stops_without_input_text() {
    for after in [None, field("Button", "OK")] {
        let r = rig(device().with_focused([field("TextField", ""), field("TextField", "a"), after.clone()])).await;
        let (message, failure) = error(call(&r, type_text("a\nb", true)).await);
        assert_eq!(
            (message.as_str(), failure),
            (
                "Typed 1 part(s) and pressed Return 1 time(s); the rest was not sent. Check with a screenshot and \
                 don't repeat: no text field has the focus after Return",
                SENT
            ),
            "{after:?}"
        );
        assert_eq!(r.ops().await, [r#"set_text(f1, "a", false)"#, ENTER], "{after:?}");
    }

    // nothing focused from the start: the first piece through `input text`, the next one has nowhere to go
    let r = rig(device().with_focused([None]).with_ime([true])).await;
    let (message, failure) = error(call(&r, type_text("a\nb", false)).await);
    assert!(message.ends_with("no text field has the focus after Return"), "{message}");
    assert_eq!(failure, SENT);
    assert_eq!(r.ops().await, [r#"input_text_ascii("a")"#, ENTER]);
}

/// Review 1: a piece after Return the agent refuses (a stale element) isn't typed another way
#[tokio::test(start_paused = true)]
async fn a_refused_part_after_return_is_not_typed_through_input_text() {
    let refused = Failure::action(Delivery::NotSent, FailureStage::Connect, "the agent is gone");
    let stale = Failure::preflight("Cannot read what the field holds, nothing was typed: no such element");
    let r = rig(device()
        .with_focused([field("TextField", ""), field("TextField", "a"), field("TextField", "a")])
        .fail_op("set_text", refused)
        .fail_op("set_text", stale))
    .await;
    let (message, failure) = error(call(&r, type_text("a\nb", false)).await);
    assert_eq!(
        (message.as_str(), failure),
        (
            "Typed 1 part(s) and pressed Return 1 time(s); the rest was not sent. Check with a screenshot and don't \
             repeat: Cannot read what the field holds, nothing was typed: no such element",
            SENT
        )
    );
    assert_eq!(
        r.ops().await,
        [r#"set_text(f1, "a", false)"#, r#"input_text_ascii("a")"#, ENTER, r#"set_text(f1, "b", false)"#],
        "the second piece never through input text"
    );
}

#[tokio::test]
async fn newline_in_a_password_is_refused_before_anything_is_sent() {
    let flagged = Some(FocusedField { id: "f1".into(), kind: "Other".into(), text: String::new(), password: true });
    for f in [field("SecureTextField", ""), flagged] {
        let r = rig(device().with_focused([f.clone()])).await;
        let (message, failure) = error(call(&r, type_text("s3cret\n", false)).await);
        assert_eq!(
            (message.as_str(), failure),
            ("No \\n in a password field; use submit to press Return", PREFLIGHT),
            "{f:?}"
        );
        assert!(r.ops().await.is_empty(), "{f:?}");
    }
}

/// Only the first piece can go through `input text` (the ones after a Return go to a field, or nowhere): it is
/// checked before anything is sent
#[tokio::test]
async fn a_non_ascii_first_part_on_the_input_text_path_refuses_everything_first() {
    let r = rig(device().with_focused([None]).with_ime([true])).await;
    let (message, failure) = error(call(&r, type_text("chào\nabc", true)).await);
    assert_eq!((message.as_str(), failure), (NOT_ASCII, PREFLIGHT));
    assert!(r.ops().await.is_empty(), "nothing typed, no Return");
}

/// Review 3: `input text` types `%s` as a space: refused before anything is sent (`ictl_android::ops` words)
#[tokio::test]
async fn percent_s_on_the_input_text_path_refuses_everything_first() {
    let r = rig(device().with_focused([None]).with_ime([true])).await;
    let (message, failure) = error(call(&r, type_text("50%sale\nabc", true)).await);
    assert_eq!(
        (message.as_str(), failure),
        ("`input text` would type the %s in the text as a space; nothing was typed", PREFLIGHT)
    );
    assert!(r.ops().await.is_empty(), "nothing typed, no Return");
}

/// A newline put in a single-line field doesn't stay as it is: the field read without its whitespace holds the
/// text, so it is unverified, not a mismatch
#[tokio::test(start_paused = true)]
async fn replace_with_newline_in_a_single_line_field_is_unverified_not_a_mismatch() {
    let r = rig(device().with_focused([field("TextField", "old"), field("TextField", "a b")])).await;
    let (text, outcome) = done(call(&r, replace("a\nb", true)).await);
    assert_eq!(text, format!("Replaced the field with 3 characters{UNVERIFIED} and pressed Return"));
    assert_eq!((outcome.field_verified, outcome.delivery), (Some(false), Some(Delivery::Sent)));
    assert_eq!(r.ops().await, [r#"set_text(f1, "a\nb", true)"#, ENTER]);

    // a multi-line field holds it as it is: verified
    let r = rig(device().with_focused([field("TextView", "old"), field("TextView", "a\nb")])).await;
    let (text, outcome) = done(call(&r, replace("a\nb", false)).await);
    assert_eq!((text.as_str(), outcome.field_verified), ("Replaced the field with 3 characters", Some(true)));
}

/// Ruling R34: no field has the focus, but a password field is on screen: `input text` (whose command line anyone on
/// the device can read) would put the text wherever the focus is, maybe a password nobody can see typed
const UNFOCUSED_PASSWORD: &str = "A password field is on screen but has no focus; tap it first, then type";

fn screen_with(kind: &str) -> Tree {
    tree_of(SCREEN, &[(kind, "Password", (20.0, 300.0, 360.0, 48.0))])
}

#[tokio::test]
async fn no_focused_field_with_a_password_field_on_screen_refuses_input_text() {
    let r =
        rig(device().with_focused([None]).with_ime([true]).with_surface(|s| s.with_trees([screen_with(SECURE)]))).await;
    let (message, failure) = error(call(&r, type_text("hello", true)).await);
    assert_eq!((message.as_str(), failure), (UNFOCUSED_PASSWORD, PREFLIGHT));
    assert!(r.ops().await.is_empty(), "nothing typed, no Return");
    assert_eq!(calls(&r, Method::Tree).await, 1, "the screen read once");
}

/// R23 holds: the keyboard up, no field focused, no password on screen: `input text`
#[tokio::test]
async fn no_focused_field_and_no_password_on_screen_still_types_through_input_text() {
    let r =
        rig(device().with_focused([None]).with_ime([true]).with_surface(|s| s.with_trees([screen_with("TextField")])))
            .await;
    let (text, _) = done(call(&r, type_text("hello", false)).await);
    assert_eq!(text, format!("Typed 5 characters{UNVERIFIED}"));
    assert_eq!(r.ops().await, [r#"input_text_ascii("hello")"#]);
    assert_eq!(calls(&r, Method::Tree).await, 1);
}

#[tokio::test]
async fn tree_unreadable_goes_ahead_with_input_text() {
    let r = rig(device()
        .with_focused([None])
        .with_ime([true])
        .with_surface(|s| s.fail_on(Method::Tree, 1, Failure::msg("UiAutomator2 is gone"))))
    .await;
    let (text, _) = done(call(&r, type_text("hello", false)).await);
    assert_eq!(text, format!("Typed 5 characters{UNVERIFIED}"));
    assert_eq!(r.ops().await, [r#"input_text_ascii("hello")"#]);
}
