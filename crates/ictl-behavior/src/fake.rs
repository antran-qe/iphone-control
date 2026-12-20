//! A scripted [`Surface`] for tests of the shared loops and of the Android daemon.
//!
//! Compiled for this crate's own tests and, for other crates, behind the `fake` feature.
//!
//! * Trees, PNGs, lock states and foreground answers are queues: each call returns the next one, and once the queue
//!   runs out the last one repeats.
//! * `fail_on(method, n, failure)` makes the n-th call (1-based) of that method fail; `fail_from(method, n, failure)`
//!   makes that call and every later one fail. A failed call still counts and does not advance a queue.
//! * Every `tap` and `swipe` attempt is logged with its arguments and outcome, in call order, failed ones included
//!   (the input was attempted). [`FakeSurface::delivered`] leaves out those that failed with `NotSent`.

use std::collections::{HashMap, VecDeque};

use ictl_ui::{Node, Rect, ScreenSize, Source, Tree, View};

use ictl_protocol::Delivery;

use crate::surface::{Failure, LockCheck, Surface};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Method {
    Screen,
    Tree,
    Screenshot,
    Tap,
    Swipe,
    LockState,
    Foreground,
}

/// One logged input
#[derive(Debug, Clone, PartialEq)]
pub enum Input {
    Tap((f64, f64)),
    Swipe { from: (f64, f64), to: (f64, f64), secs: f64 },
}

/// A frame as `(x, y, w, h)`
pub type Frame = (f64, f64, f64, f64);

/// A row of [`tree_of`]: `(kind, label, frame)`
pub type Row<'a> = (&'a str, &'a str, Frame);

/// One logged `tap` or `swipe` attempt and how it ended
#[derive(Debug, Clone, PartialEq)]
pub struct Attempt {
    pub input: Input,
    /// `None` when the call succeeded
    pub failure: Option<Failure>,
}

impl Attempt {
    /// Whether the input may have reached the device: it succeeded, or failed without saying it was `NotSent`
    pub fn delivered(&self) -> bool {
        self.failure.as_ref().and_then(|f| f.action).is_none_or(|a| a.delivery != Delivery::NotSent)
    }
}

/// Build a [`Tree`] from `(kind, label, frame)` rows, `frame` being `(x, y, w, h)`, under one full-screen
/// `Application` root. Kinds are iOS names (`Button`, `Keyboard`, `Alert`, ...).
pub fn tree_of(screen: ScreenSize, rows: &[Row<'_>]) -> Tree {
    tree_from(None, screen, rows)
}

/// [`tree_of`] read in the app `app`: the source names it, so [`Tree::app_bundle`] is `Some(app)`
pub fn tree_in(app: &str, screen: ScreenSize, rows: &[Row<'_>]) -> Tree {
    tree_from(Some(app), screen, rows)
}

fn tree_from(app: Option<&str>, screen: ScreenSize, rows: &[Row<'_>]) -> Tree {
    let children = rows
        .iter()
        .map(|&(kind, label, (x, y, w, h))| Node {
            kind: kind.into(),
            label: label.into(),
            name: label.into(),
            frame: Rect { x, y, w, h },
            ..Node::default()
        })
        .collect();
    let root = Node {
        kind: "Application".into(),
        frame: Rect { x: 0.0, y: 0.0, w: screen.width, h: screen.height },
        children,
        ..Node::default()
    };
    let source = Source { roots: vec![root], app_bundle: app.map(str::to_owned), ..Source::default() };
    Tree::of(&source, View::from(screen))
}

pub struct FakeSurface {
    screen: ScreenSize,
    trees: VecDeque<Tree>,
    last_tree: Tree,
    pngs: VecDeque<Vec<u8>>,
    last_png: Vec<u8>,
    locks: VecDeque<LockCheck>,
    last_lock: LockCheck,
    foregrounds: VecDeque<Option<String>>,
    last_foreground: Option<String>,
    failures: HashMap<(Method, usize), Failure>,
    failures_from: HashMap<Method, (usize, Failure)>,
    calls: HashMap<Method, usize>,
    attempts: Vec<Attempt>,
}

impl FakeSurface {
    pub fn new(screen: ScreenSize) -> Self {
        Self {
            screen,
            trees: VecDeque::new(),
            last_tree: Tree::default(),
            pngs: VecDeque::new(),
            last_png: Vec::new(),
            locks: VecDeque::new(),
            last_lock: LockCheck::default(),
            foregrounds: VecDeque::new(),
            last_foreground: None,
            failures: HashMap::new(),
            failures_from: HashMap::new(),
            calls: HashMap::new(),
            attempts: Vec::new(),
        }
    }

    /// Queue the trees `tree()` returns, in order; the last one repeats
    pub fn with_trees(mut self, trees: impl IntoIterator<Item = Tree>) -> Self {
        self.trees.extend(trees);
        self
    }

    /// Queue the PNGs `screenshot_png()` returns, in order; the last one repeats
    pub fn with_pngs(mut self, pngs: impl IntoIterator<Item = Vec<u8>>) -> Self {
        self.pngs.extend(pngs);
        self
    }

    /// Queue the answers of `lock_state()`; the last one repeats. Unlocked and certain when none is queued
    pub fn with_locks(mut self, locks: impl IntoIterator<Item = LockCheck>) -> Self {
        self.locks.extend(locks);
        self
    }

    /// Queue the answers of `foreground()`; the last one repeats. `None` (unknown) when none is queued
    pub fn with_foregrounds<'a>(mut self, ids: impl IntoIterator<Item = Option<&'a str>>) -> Self {
        self.foregrounds.extend(ids.into_iter().map(|id| id.map(str::to_owned)));
        self
    }

    /// Make the `n`-th call (1-based) of `method` fail with `failure`
    ///
    /// # Panics
    /// When a failure is already scripted for that call
    pub fn fail_on(mut self, method: Method, n: usize, failure: Failure) -> Self {
        assert!(self.failures.insert((method, n), failure).is_none(), "{method:?} call {n} already has a failure");
        self
    }

    /// Make the `n`-th call (1-based) of `method` and every later one fail with `failure`
    ///
    /// # Panics
    /// When `method` already has a `fail_from`
    pub fn fail_from(mut self, method: Method, n: usize, failure: Failure) -> Self {
        assert!(self.failures_from.insert(method, (n, failure)).is_none(), "{method:?} already fails from a call");
        self
    }

    /// How many times `method` was called, failed calls included
    pub fn calls(&self, method: Method) -> usize {
        self.calls.get(&method).copied().unwrap_or(0)
    }

    /// Every `tap` and `swipe` attempt so far, in order, with how each ended
    pub fn attempts(&self) -> &[Attempt] {
        &self.attempts
    }

    /// The inputs of every attempt, failed ones included
    pub fn inputs(&self) -> Vec<Input> {
        self.attempts.iter().map(|a| a.input.clone()).collect()
    }

    /// The inputs that may have reached the device: attempts that did not fail with `NotSent`
    pub fn delivered(&self) -> Vec<Input> {
        self.attempts.iter().filter(|a| a.delivered()).map(|a| a.input.clone()).collect()
    }

    /// The points of every `tap` attempt, failed ones included
    pub fn taps(&self) -> Vec<(f64, f64)> {
        self.attempts.iter().filter_map(|a| if let Input::Tap(p) = a.input { Some(p) } else { None }).collect()
    }

    /// Count the call and return the failure scripted for it, if any
    fn begin(&mut self, method: Method) -> Result<(), Failure> {
        let n = self.calls.entry(method).or_default();
        *n += 1;
        let n = *n;
        if let Some(f) = self.failures.remove(&(method, n)) {
            return Err(f);
        }
        match self.failures_from.get(&method) {
            Some((from, f)) if n >= *from => Err(f.clone()),
            _ => Ok(()),
        }
    }

    /// Log an input attempt, then let it succeed or fail as scripted, recording which
    fn attempt(&mut self, method: Method, input: Input) -> Result<(), Failure> {
        let result = self.begin(method);
        self.attempts.push(Attempt { input, failure: result.clone().err() });
        result
    }
}

fn next<T: Clone>(queue: &mut VecDeque<T>, last: &mut T) -> T {
    if let Some(v) = queue.pop_front() {
        *last = v;
    }
    last.clone()
}

impl Surface for FakeSurface {
    async fn screen(&mut self) -> Result<ScreenSize, Failure> {
        self.begin(Method::Screen)?;
        Ok(self.screen)
    }

    async fn tree(&mut self) -> Result<Tree, Failure> {
        self.begin(Method::Tree)?;
        Ok(next(&mut self.trees, &mut self.last_tree))
    }

    async fn screenshot_png(&mut self) -> Result<Vec<u8>, Failure> {
        self.begin(Method::Screenshot)?;
        Ok(next(&mut self.pngs, &mut self.last_png))
    }

    async fn tap(&mut self, at: (f64, f64)) -> Result<(), Failure> {
        self.attempt(Method::Tap, Input::Tap(at))
    }

    async fn swipe(&mut self, from: (f64, f64), to: (f64, f64), secs: f64) -> Result<(), Failure> {
        self.attempt(Method::Swipe, Input::Swipe { from, to, secs })
    }

    async fn lock_state(&mut self) -> Result<LockCheck, Failure> {
        self.begin(Method::LockState)?;
        Ok(next(&mut self.locks, &mut self.last_lock))
    }

    async fn foreground(&mut self) -> Result<Option<String>, Failure> {
        self.begin(Method::Foreground)?;
        Ok(next(&mut self.foregrounds, &mut self.last_foreground))
    }
}

#[cfg(test)]
mod tests {
    use ictl_protocol::{Delivery, FailureStage};

    use super::*;

    const SCREEN: ScreenSize = ScreenSize { width: 400.0, height: 800.0 };

    fn labels(t: &Tree) -> Vec<String> {
        t.elements.iter().map(|e| e.label.clone()).collect()
    }

    #[tokio::test(start_paused = true)]
    async fn fake_replays_and_logs() {
        let one = tree_of(SCREEN, &[("Button", "One", (10.0, 100.0, 100.0, 40.0))]);
        let two = tree_of(SCREEN, &[("Button", "Two", (10.0, 100.0, 100.0, 40.0))]);
        let mut s = FakeSurface::new(SCREEN)
            .with_trees([one, two])
            .with_pngs([vec![1], vec![2]])
            .with_locks([LockCheck { locked: true, uncertain: false }])
            .fail_on(Method::Tap, 2, Failure::action(Delivery::Sent, FailureStage::Reply, "lost"));

        assert_eq!(labels(&s.tree().await.unwrap()), ["One"]);
        assert_eq!(labels(&s.tree().await.unwrap()), ["Two"]);
        assert_eq!(labels(&s.tree().await.unwrap()), ["Two"]);
        assert_eq!(s.calls(Method::Tree), 3);

        assert_eq!(s.screenshot_png().await.unwrap(), [1]);
        assert_eq!(s.screenshot_png().await.unwrap(), [2]);
        assert_eq!(s.screenshot_png().await.unwrap(), [2]);

        assert_eq!(s.screen().await.unwrap(), SCREEN);
        assert!(s.lock_state().await.unwrap().locked);
        assert!(s.lock_state().await.unwrap().locked);

        s.tap((5.0, 6.0)).await.unwrap();
        let err = s.tap((7.0, 8.0)).await.unwrap_err();
        assert_eq!(err.message, "lost");
        assert_eq!(
            err.action,
            Some(ictl_protocol::ActionFailure { delivery: Delivery::Sent, stage: FailureStage::Reply })
        );
        s.tap((9.0, 10.0)).await.unwrap();
        s.swipe((1.0, 2.0), (3.0, 4.0), 0.5).await.unwrap();

        assert_eq!(s.calls(Method::Tap), 3);
        assert_eq!(s.taps(), [(5.0, 6.0), (7.0, 8.0), (9.0, 10.0)]);
        assert_eq!(s.inputs().last(), Some(&Input::Swipe { from: (1.0, 2.0), to: (3.0, 4.0), secs: 0.5 }));
        assert_eq!(s.attempts()[1].failure.as_ref().unwrap().message, "lost");
        assert!(s.attempts()[0].failure.is_none());
    }

    #[tokio::test]
    async fn failed_read_does_not_advance_the_queue() {
        let one = tree_of(SCREEN, &[("Button", "One", (10.0, 100.0, 100.0, 40.0))]);
        let two = tree_of(SCREEN, &[("Button", "Two", (10.0, 100.0, 100.0, 40.0))]);
        let mut s = FakeSurface::new(SCREEN).with_trees([one, two]).fail_on(Method::Tree, 1, Failure::msg("boom"));
        assert_eq!(s.tree().await.unwrap_err().message, "boom");
        assert_eq!(labels(&s.tree().await.unwrap()), ["One"]);
    }

    #[tokio::test]
    async fn empty_queues_give_neutral_answers() {
        let mut s = FakeSurface::new(SCREEN);
        assert!(s.tree().await.unwrap().elements.is_empty());
        assert!(s.screenshot_png().await.unwrap().is_empty());
        assert_eq!(s.lock_state().await.unwrap(), LockCheck::default());
        assert_eq!(s.foreground().await.unwrap(), None);
    }

    #[tokio::test]
    async fn foregrounds_replay_count_and_fail() {
        let mut s = FakeSurface::new(SCREEN).with_foregrounds([Some("a"), None, Some("b")]).fail_on(
            Method::Foreground,
            2,
            Failure::msg("dumpsys failed"),
        );
        assert_eq!(s.foreground().await.unwrap().as_deref(), Some("a"));
        assert_eq!(s.foreground().await.unwrap_err().message, "dumpsys failed");
        assert_eq!(s.foreground().await.unwrap(), None);
        assert_eq!(s.foreground().await.unwrap().as_deref(), Some("b"));
        assert_eq!(s.foreground().await.unwrap().as_deref(), Some("b"));
        assert_eq!(s.calls(Method::Foreground), 5);
    }

    #[test]
    fn tree_in_names_the_app() {
        assert_eq!(tree_in("a", SCREEN, &[]).app_bundle.as_deref(), Some("a"));
        assert_eq!(tree_of(SCREEN, &[]).app_bundle, None);
    }

    #[test]
    fn tree_of_applies_ios_kinds() {
        let t = tree_of(
            SCREEN,
            &[
                ("Button", "Under", (10.0, 550.0, 100.0, 40.0)),
                ("Button", "Above", (10.0, 100.0, 100.0, 40.0)),
                ("Keyboard", "", (0.0, 500.0, 400.0, 300.0)),
            ],
        );
        let find = |label: &str| t.elements.iter().find(|e| e.label == label).unwrap();
        assert!(matches!(t.tap_point(find("Under")), ictl_ui::TapPoint::Covered { .. }));
        assert_eq!(t.tap_point(find("Above")), ictl_ui::TapPoint::Center((60.0, 120.0)));
    }

    #[tokio::test]
    async fn attempts_record_outcomes_and_delivered_skips_not_sent() {
        let mut s = FakeSurface::new(SCREEN)
            .fail_on(Method::Tap, 1, Failure::preflight("agent down"))
            .fail_on(Method::Tap, 2, Failure::action(Delivery::Sent, FailureStage::Reply, "timeout"))
            .fail_on(Method::Swipe, 1, Failure::msg("plain"));
        assert!(s.tap((1.0, 1.0)).await.is_err());
        assert!(s.tap((2.0, 2.0)).await.is_err());
        assert!(s.tap((3.0, 3.0)).await.is_ok());
        assert!(s.swipe((0.0, 0.0), (1.0, 1.0), 0.1).await.is_err());

        assert_eq!(s.inputs().len(), 4);
        assert_eq!(s.attempts()[0].failure.as_ref().unwrap().message, "agent down");
        assert!(s.attempts()[2].failure.is_none());
        let delivered = s.delivered();
        assert_eq!(
            delivered,
            [
                Input::Tap((2.0, 2.0)),
                Input::Tap((3.0, 3.0)),
                Input::Swipe { from: (0.0, 0.0), to: (1.0, 1.0), secs: 0.1 }
            ]
        );
    }

    #[tokio::test]
    async fn fail_from_fails_every_call_after() {
        let mut s = FakeSurface::new(SCREEN).fail_from(Method::Screen, 2, Failure::msg("gone"));
        assert!(s.screen().await.is_ok());
        assert!(s.screen().await.is_err());
        assert!(s.screen().await.is_err());
    }

    #[test]
    #[should_panic(expected = "already has a failure")]
    fn duplicate_fail_on_panics() {
        let _ = FakeSurface::new(SCREEN).fail_on(Method::Tap, 1, Failure::msg("a")).fail_on(
            Method::Tap,
            1,
            Failure::msg("b"),
        );
    }
}
