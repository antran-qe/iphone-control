//! Waiting for a text (or a selector match) to appear on, or disappear from, the screen.
//!
//! Ported from the WDA path of `ictl-daemon/src/tools/observe.rs` at commit `46b36f6`. The loop times itself with
//! [`tokio::time::Instant`], like the loops in `observe` here.

use std::time::Duration;

use ictl_protocol::ElementSelector;
use tokio::time::Instant;

use crate::selector::{describe_selector, ui_selector};
use crate::surface::{Failure, Surface};
use crate::wait::{Waited, wait_interrupted, wait_locked, wait_match, wait_timeout};

/// Wait for `text` (or the `selector` match) to appear on, or with `disappeared` to be absent from, a screen read
/// in full: one read every 300 ms, at most `timeout`. `may_continue` returning false (the task was paused or taken
/// over, the caller went away) stops the wait.
///
/// Absent only counts when the phone is known to be unlocked (the lock screen lacks the text too): locked fails
/// with [`wait_locked`]; an uncertain answer or a failed check is [`Waited::Covered`], asked again on the next read.
///
/// Port of `Daemon::wait_for` (`ictl-daemon/src/tools/observe.rs:362`, commit `46b36f6`), WDA path. Left out:
/// `ensure_unlocked`, which the daemon does before calling this; the native route (`native_wait_for`); WDA's
/// `begin_polling`/`end_polling` (a WDA setting that skips its idle wait while polling) and its view read every 2 s
/// (a [`Surface::tree`] read is already placed on the screen).
pub async fn wait_for<S: Surface>(
    s: &mut S,
    text: &str,
    selector: &ElementSelector,
    timeout: Duration,
    disappeared: bool,
    may_continue: &mut (dyn FnMut() -> bool + Send),
) -> Result<String, Failure> {
    let t0 = Instant::now();
    let sel = ui_selector(text, selector);
    let desc = describe_selector(text, selector);
    loop {
        let tree = s.tree().await?;
        let why = match wait_match(&tree, sel, &desc, disappeared, t0.elapsed()) {
            Some(result) if !disappeared => return Ok(result),
            // the lock screen lacks the text too: asked only when it would count as gone
            Some(result) => match s.lock_state().await {
                Ok(c) if c.locked => return Err(Failure::msg(wait_locked())),
                Ok(c) if !c.uncertain => return Ok(result),
                Ok(_) => Waited::Covered,
                // not known whether locked: not gone yet, asked again on the next read
                Err(_) => Waited::Covered,
            },
            None => Waited::after(&tree, sel, disappeared),
        };
        if t0.elapsed() >= timeout {
            return Err(Failure::msg(wait_timeout(&desc, !selector.is_empty(), timeout, why)));
        }
        if !may_continue() {
            return Err(Failure::msg(wait_interrupted(&desc, t0.elapsed())));
        }
        tokio::time::sleep(Duration::from_millis(300).min(timeout.saturating_sub(t0.elapsed()))).await;
    }
}
