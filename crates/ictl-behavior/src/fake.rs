//! A scripted [`Surface`] for tests of the shared loops and of the Android daemon.
//!
//! Compiled for this crate's own tests and, for other crates, behind the `fake` feature.
//!
//! * Trees and PNGs are queues: each read returns the next one, and once the queue runs out the last one repeats.
//! * `fail_on(method, n, failure)` makes the n-th call (1-based) of that method fail. A failed call still counts
//!   and, for `tap` and `swipe`, is still logged (the input was attempted); it does not advance a queue.
//! * Every `tap` and `swipe` is logged with its arguments, in call order.

use std::collections::{HashMap, VecDeque};

use ictl_ui::{Node, Rect, ScreenSize, Source, Tree, View};

use crate::surface::{Failure, LockCheck, Surface};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Method {
    Screen,
    Tree,
    Screenshot,
    Tap,
    Swipe,
    LockState,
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

/// Build a [`Tree`] from `(kind, label, frame)` rows, `frame` being `(x, y, w, h)`, under one full-screen
/// `Application` root. Kinds are iOS names (`Button`, `Keyboard`, `Alert`, ...).
pub fn tree_of(screen: ScreenSize, rows: &[Row<'_>]) -> Tree {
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
    Tree::of(&Source { roots: vec![root], ..Source::default() }, View::from(screen))
}

pub struct FakeSurface {
    screen: ScreenSize,
    trees: VecDeque<Tree>,
    last_tree: Tree,
    pngs: VecDeque<Vec<u8>>,
    last_png: Vec<u8>,
    locks: VecDeque<LockCheck>,
    last_lock: LockCheck,
    failures: HashMap<(Method, usize), Failure>,
    calls: HashMap<Method, usize>,
    inputs: Vec<Input>,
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
            failures: HashMap::new(),
            calls: HashMap::new(),
            inputs: Vec::new(),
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

    /// Make the `n`-th call (1-based) of `method` fail with `failure`
    pub fn fail_on(mut self, method: Method, n: usize, failure: Failure) -> Self {
        self.failures.insert((method, n), failure);
        self
    }

    /// How many times `method` was called, failed calls included
    pub fn calls(&self, method: Method) -> usize {
        self.calls.get(&method).copied().unwrap_or(0)
    }

    /// Every `tap` and `swipe` so far, in order
    pub fn inputs(&self) -> &[Input] {
        &self.inputs
    }

    pub fn taps(&self) -> Vec<(f64, f64)> {
        self.inputs.iter().filter_map(|i| if let Input::Tap(p) = i { Some(*p) } else { None }).collect()
    }

    /// Count the call and return the failure scripted for it, if any
    fn begin(&mut self, method: Method) -> Result<(), Failure> {
        let n = self.calls.entry(method).or_default();
        *n += 1;
        match self.failures.remove(&(method, *n)) {
            Some(f) => Err(f),
            None => Ok(()),
        }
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
        self.inputs.push(Input::Tap(at));
        self.begin(Method::Tap)
    }

    async fn swipe(&mut self, from: (f64, f64), to: (f64, f64), secs: f64) -> Result<(), Failure> {
        self.inputs.push(Input::Swipe { from, to, secs });
        self.begin(Method::Swipe)
    }

    async fn lock_state(&mut self) -> Result<LockCheck, Failure> {
        self.begin(Method::LockState)?;
        Ok(next(&mut self.locks, &mut self.last_lock))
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
    }

    #[test]
    fn tree_of_applies_ios_kinds() {
        let t = tree_of(
            SCREEN,
            &[("Button", "OK", (10.0, 100.0, 100.0, 40.0)), ("Keyboard", "", (0.0, 500.0, 400.0, 300.0))],
        );
        assert!(t.elements.iter().any(|e| e.label == "OK"));
    }
}
