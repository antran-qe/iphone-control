//! The iOS daemon's device loops, ported to run over any [`Surface`](crate::Surface).
//!
//! Unlike the copied modules (tracked in `ios-sources.json`), these are ports: the WDA path of each loop rewritten
//! against the [`Surface`](crate::Surface) trait, keeping its decisions, waits and wording. Each one's doc comment
//! names the iOS file, line and commit it was ported from, so a later change upstream can be compared by hand.

mod observe;
mod scroll;
mod tap;
mod wait;

pub use observe::{SHOT_VIA, SWIPED_TREE_FRESH, list_elements, settle, tree};
pub use scroll::scroll_collect;
pub use tap::{TapTarget, tap_element};
pub use wait::wait_for;

#[cfg(test)]
mod tests;
