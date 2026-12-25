//! What tells when the device under test, or its agent, goes away and comes back ([`OfflineWatch`], [`AgentWatch`]):
//! pure state machines on what the daemon passes them (the time, what the round found, how a start ended). They say
//! what to tell; the daemon pushes it ([`super::Alerts::push`])

use std::time::{Duration, Instant};

use ictl_android::identity::DeviceId;

use super::Event;

/// Starts in a row that don't bring the agent to work before it is told down: with the waits between them (60, 120 s)
/// three to four minutes
const AGENT_DOWN_STARTS: u32 = 3;

/// The device under test, the one controlled last, and how long it has been away ([`Event::DeviceOffline`],
/// [`Event::DeviceOnline`]):
/// - it stays the device under test while it is away, even when the daemon controls another one meanwhile; found
///   again and not controlled, or another one pinned or selected, the one controlled takes its place (the user moved
///   on);
/// - away for the limit (`OFFLINE_ALERT_MIN`) it is told once, and once when it is back; a shorter drop, never;
/// - no device controlled since the watch started is told the same way, and the first one controlled after that; how
///   depends on what the rounds found ([`Seen`]): no device at all, or devices none of which is controlled
#[derive(Debug)]
pub(crate) struct OfflineWatch {
    under: UnderTest,
}

#[derive(Debug)]
enum UnderTest {
    /// No device controlled since the watch started
    Nothing(Away),
    /// The user moved on to a device not controlled yet: nothing is watched until one is
    MovedOn,
    /// The device controlled last, by its id and its name; `away`: since when it isn't found
    Device { id: DeviceId, name: String, away: Option<Away> },
}

impl UnderTest {
    fn device(id: &DeviceId, name: &str) -> Self {
        Self::Device { id: id.clone(), name: name.to_owned(), away: None }
    }
}

/// What a round found of the devices, for [`OfflineWatch`] while no device has been controlled since it started
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Seen {
    /// No device at all: none adb lists, usable or not
    Nothing,
    /// Devices adb lists (usable or not), none controlled. `state`: the daemon's state for people when it says why
    /// (never a serial)
    Uncontrolled { state: Option<String> },
    /// Nothing to tell: another alert says it (a device waiting for its USB debugging to be allowed), or it is so by
    /// design (the default instance beside named ones, no device selected for it)
    Quiet,
}

/// A time away: since when, and whether it was told
#[derive(Debug)]
struct Away {
    since: Instant,
    told: bool,
}

impl Away {
    fn new(since: Instant) -> Self {
        Self { since, told: false }
    }

    /// The whole minutes away at `now`
    fn minutes(&self, now: Instant) -> u64 {
        now.saturating_duration_since(self.since).as_secs() / 60
    }

    /// Whether it is to be told now: away for `after` and not told yet; never when `after` is zero (the alert is off).
    /// Told from here
    fn due(&mut self, now: Instant, after: Duration) -> bool {
        let due = !self.told && !after.is_zero() && now.saturating_duration_since(self.since) >= after;
        self.told |= due;
        due
    }
}

impl OfflineWatch {
    /// No device controlled yet, from `now`
    pub(crate) fn new(now: Instant) -> Self {
        Self { under: UnderTest::Nothing(Away::new(now)) }
    }

    /// What the round at `now` found: `current`, the device controlled (its id and name); `chosen`, the one pinned or
    /// selected; `present`, whether a device is among those found; `on_wifi`, whether Wi-Fi control was turned on for a
    /// device (its going away then says how to get it back); `seen`, what was found when nothing is controlled. What to
    /// tell of the device under test, `after` the limit of a time away (zero: never told, still tracked)
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn observe(
        &mut self,
        now: Instant,
        after: Duration,
        current: Option<(&DeviceId, &str)>,
        chosen: Option<&DeviceId>,
        present: &dyn Fn(&DeviceId) -> bool,
        on_wifi: &dyn Fn(&DeviceId) -> bool,
        seen: &Seen,
    ) -> Option<Event> {
        match &mut self.under {
            UnderTest::Nothing(away) => match current {
                Some((id, name)) => {
                    let back = away.told.then(|| Event::DeviceOnline {
                        minutes: away.minutes(now),
                        name: name.to_owned(),
                        still_using: None,
                    });
                    self.under = UnderTest::device(id, name);
                    back
                }
                None => {
                    let minutes = away.minutes(now);
                    let e = match seen {
                        // not told, and not spent: still told once it is another
                        Seen::Quiet => return None,
                        Seen::Nothing => Event::DeviceOffline { minutes, name: None, now_using: None, wifi: false },
                        Seen::Uncontrolled { state } => Event::Uncontrolled { minutes, state: state.clone() },
                    };
                    away.due(now, after).then_some(e)
                }
            },
            UnderTest::MovedOn => {
                if let Some((id, name)) = current {
                    self.under = UnderTest::device(id, name);
                }
                None
            }
            UnderTest::Device { id, name, away } => {
                let (controlled, other) = match current {
                    Some((c, n)) if c == id => {
                        n.clone_into(name);
                        (true, None)
                    }
                    Some((_, n)) => (false, Some(n.to_owned())),
                    None => (false, None),
                };
                let here = controlled || present(id);
                let mut back = None;
                if here && let Some(gone) = away.take() {
                    back = gone.told.then(|| Event::DeviceOnline {
                        minutes: gone.minutes(now),
                        name: name.clone(),
                        still_using: other.clone(),
                    });
                }
                // found and not controlled, or another one pinned or selected: the user moved on
                let chose_another = chosen.is_some_and(|c| c != id);
                if !controlled && (here || chose_another) {
                    match current {
                        Some((c, n)) => self.under = UnderTest::device(c, n),
                        None if chose_another => self.under = UnderTest::MovedOn,
                        None => {}
                    }
                    return back;
                }
                if here {
                    return back;
                }
                let gone = away.get_or_insert_with(|| Away::new(now));
                gone.due(now, after).then(|| Event::DeviceOffline {
                    minutes: gone.minutes(now),
                    name: Some(name.clone()),
                    now_using: other,
                    wifi: on_wifi(id),
                })
            }
        }
    }
}

impl OfflineWatch {
    /// The user cut the device `id` off on purpose (`wifi off` of a phone reached over Wi-Fi alone): its going away
    /// isn't told, nor its coming back. As when the user moves on, nothing is watched until a device is controlled
    /// again; the device under test is another one, nothing changes
    pub(crate) fn let_go(&mut self, id: &DeviceId) {
        if matches!(&self.under, UnderTest::Device { id: under, .. } if under == id) {
            self.under = UnderTest::MovedOn;
        }
    }
}

/// The agent's starts on the device controlled that didn't bring it to work, in a row ([`Event::AgentDown`],
/// [`Event::AgentBack`]): a start that failed, and an agent lost (a zombie that never passed a check too). Kept apart
/// from the agent's supervision, which starts over when the device is connected again
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct AgentWatch {
    failures: u32,
    /// [`Event::AgentDown`] was told
    down: bool,
}

impl AgentWatch {
    /// A start that didn't bring the agent to work, `why`: [`Event::AgentDown`] when it is the
    /// [`AGENT_DOWN_STARTS`]-th in a row
    pub(crate) fn failed(&mut self, why: &str) -> Option<Event> {
        self.failures = self.failures.saturating_add(1);
        let down = self.failures == AGENT_DOWN_STARTS;
        self.down |= down;
        down.then(|| Event::AgentDown { why: why.to_owned() })
    }

    /// The agent passed a check: counted from none again. [`Event::AgentBack`] when it was told down
    pub(crate) fn ready(&mut self) -> Option<Event> {
        let back = self.down;
        self.forget();
        back.then_some(Event::AgentBack)
    }

    /// Another device: what was counted on the one before is forgotten, its recovery too
    pub(crate) fn forget(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests;
