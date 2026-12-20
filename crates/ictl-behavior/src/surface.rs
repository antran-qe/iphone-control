//! What the shared loops need from a device, and what a failed call carries.
//!
//! The iOS daemon's loops (settle, list_elements, wait_for, tap_element, scroll_collect) talk to WDA. The Android
//! daemon runs the same loops against any [`Surface`], so the decisions stay in one place and the device is the
//! only thing that differs.
//!
//! Every method returns `impl Future<..> + Send` instead of being an `async fn`: a public `async fn` in a trait
//! says nothing about `Send`, and the daemon's request futures must be `Send`.

use std::fmt;
use std::future::Future;
use std::time::Instant;

use ictl_protocol::{ActionFailure, Delivery, FailureStage};
use ictl_ui::{ScreenSize, Tree};

use crate::settle;

/// A device call that failed: the message for the caller and, when an input may have been involved, how far it got.
///
/// Mirrors the iOS daemon's `Error::Msg` and `Error::Action`.
#[derive(Debug, Clone, PartialEq)]
pub struct Failure {
    pub message: String,
    pub action: Option<ActionFailure>,
}

impl Failure {
    /// A failure with no delivery classification (a read, or a decision that sent nothing)
    pub fn msg(message: impl fmt::Display) -> Self {
        Self { message: message.to_string(), action: None }
    }

    pub fn action(delivery: Delivery, stage: FailureStage, message: impl fmt::Display) -> Self {
        Self { message: message.to_string(), action: Some(ActionFailure { delivery, stage }) }
    }

    /// Stopped before anything was sent
    pub fn preflight(message: impl fmt::Display) -> Self {
        Self::action(Delivery::NotSent, FailureStage::Preflight, message)
    }

    /// The input went out and only the check afterwards failed
    pub fn readback(message: impl fmt::Display) -> Self {
        Self::action(Delivery::Sent, FailureStage::Readback, message)
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Failure {}

/// Whether the device is locked. `uncertain` means the answer is a guess (the check itself failed or was ambiguous).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LockCheck {
    pub locked: bool,
    pub uncertain: bool,
}

/// The device as the shared loops see it. Coordinates are in dp (points on iOS), in the current orientation.
pub trait Surface {
    /// Screen size in dp, in the current orientation
    fn screen(&mut self) -> impl Future<Output = Result<ScreenSize, Failure>> + Send;

    /// A fresh read of the element tree (never a cached one)
    fn tree(&mut self) -> impl Future<Output = Result<Tree, Failure>> + Send;

    fn screenshot_png(&mut self) -> impl Future<Output = Result<Vec<u8>, Failure>> + Send;

    fn tap(&mut self, at: (f64, f64)) -> impl Future<Output = Result<(), Failure>> + Send;

    fn swipe(
        &mut self,
        from: (f64, f64),
        to: (f64, f64),
        secs: f64,
    ) -> impl Future<Output = Result<(), Failure>> + Send;

    fn lock_state(&mut self) -> impl Future<Output = Result<LockCheck, Failure>> + Send;
}

/// What the loops remember between calls: the Android counterpart of the fields of the iOS `SessionCaches` that
/// they use.
#[derive(Default)]
pub struct Caches {
    /// What was read since the last action finished
    pub seen: settle::Seen,
    /// The screen before the latest action started, to tell afterwards whether anything changed
    pub before_action: Option<settle::Seen>,
    /// How many times in a row the same action left the screen unchanged
    pub repeats: settle::Repeats,
    /// The last tree read and when; reused only when the caller allows it, dropped after an action
    pub elements: Option<(Instant, Tree)>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failure_constructors_mirror_ios() {
        assert_eq!(Failure::msg("x"), Failure { message: "x".into(), action: None });
        let pre = Failure::preflight("p").action.unwrap();
        assert_eq!((pre.delivery, pre.stage), (Delivery::NotSent, FailureStage::Preflight));
        let rb = Failure::readback("r").action.unwrap();
        assert_eq!((rb.delivery, rb.stage), (Delivery::Sent, FailureStage::Readback));
        let a = Failure::action(Delivery::Unknown, FailureStage::Reply, "a");
        assert_eq!(a.action, Some(ActionFailure { delivery: Delivery::Unknown, stage: FailureStage::Reply }));
        assert_eq!(a.to_string(), "a");
    }

    #[test]
    fn caches_start_empty() {
        let c = Caches::default();
        assert!(c.before_action.is_none() && c.elements.is_none());
    }

    /// The futures of a generic loop over `S: Surface + Send` must be `Send` (ruling R6)
    fn assert_send<T: Send>(_: T) {}

    async fn touch_every_method<S: Surface + Send>(s: &mut S) -> Result<(), Failure> {
        s.screen().await?;
        s.tree().await?;
        s.screenshot_png().await?;
        s.tap((1.0, 2.0)).await?;
        s.swipe((1.0, 2.0), (3.0, 4.0), 0.3).await?;
        s.lock_state().await?;
        Ok(())
    }

    #[test]
    fn generic_loop_futures_are_send() {
        fn check<S: Surface + Send>(s: &mut S) {
            assert_send(touch_every_method(s));
        }
        let _ = check::<crate::fake::FakeSurface>;
    }
}
