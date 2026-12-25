//! The watchers on their own: the time passed in, never slept

use super::*;

const MIN: Duration = Duration::from_secs(60);
const LIMIT: Duration = Duration::from_secs(600);
const PIXEL: &str = "Pixel 8a";
const EMU: &str = "emu";

fn pixel() -> DeviceId {
    DeviceId::parse("0A1B2C3D4E5F").unwrap()
}

fn emu() -> DeviceId {
    DeviceId::parse("emulator:emu").unwrap()
}

/// A watch with the Pixel controlled from `t0`, and what the round finds each time
struct Rounds {
    t0: Instant,
    watch: OfflineWatch,
}

impl Rounds {
    fn new(after: Duration) -> Self {
        let t0 = Instant::now();
        let mut r = Self { t0, watch: OfflineWatch::new(t0) };
        assert_eq!(r.see(Duration::ZERO, after, Some((&pixel(), PIXEL)), None, &[pixel()]), None);
        r
    }

    /// A round `at` after `t0`: `current` controlled, `chosen` pinned or selected, `found` the devices found
    fn see(
        &mut self,
        at: Duration,
        after: Duration,
        current: Option<(&DeviceId, &str)>,
        chosen: Option<&DeviceId>,
        found: &[DeviceId],
    ) -> Option<Event> {
        let seen = if found.is_empty() { Seen::Nothing } else { Seen::Uncontrolled { state: None } };
        self.watch.observe(self.t0 + at, after, current, chosen, &|id| found.contains(id), &|_| false, &seen)
    }

    /// A round with the Pixel gone, nothing controlled
    fn gone(&mut self, at: Duration) -> Option<Event> {
        self.see(at, LIMIT, None, None, &[])
    }

    /// A round with the Pixel controlled again
    fn back(&mut self, at: Duration) -> Option<Event> {
        self.see(at, LIMIT, Some((&pixel(), PIXEL)), None, &[pixel()])
    }

    /// A round with the Pixel gone and the emulator controlled instead (automatic)
    fn on_emu(&mut self, at: Duration) -> Option<Event> {
        self.see(at, LIMIT, Some((&emu(), EMU)), None, &[emu()])
    }
}

#[test]
fn short_drops_never_alert() {
    let mut r = Rounds::new(LIMIT);
    for m in 1..=9 {
        assert_eq!(r.gone(MIN * m), None, "gone {m} min");
    }
    assert_eq!(r.back(MIN * 9 + MIN / 2), None);
    // gone again: counted from now, not from the first drop
    for m in 10..=18 {
        assert_eq!(r.gone(MIN * m), None, "gone again, at {m} min");
    }
    assert_eq!(r.back(MIN * 18 + MIN / 2), None);
    assert_eq!(r.back(MIN * 40), None);
}

#[test]
fn gone_past_the_limit_alerts_once_naming_the_device_now_used() {
    let mut r = Rounds::new(LIMIT);
    assert_eq!(r.gone(MIN), None);
    // the daemon moved on by itself: the Pixel is still the device under test
    for m in 2..10 {
        assert_eq!(r.on_emu(MIN * m), None, "{m} min");
    }
    assert_eq!(
        r.on_emu(MIN * 11),
        Some(Event::DeviceOffline { minutes: 10, name: Some(PIXEL.into()), now_using: Some(EMU.into()), wifi: false })
    );
    assert_eq!(r.on_emu(MIN * 12), None, "once");
    assert_eq!(r.on_emu(MIN * 21), None, "still once");
    // and with nothing controlled meanwhile: the daemon waits for it
    let mut r = Rounds::new(LIMIT);
    assert_eq!(r.gone(MIN), None);
    assert_eq!(
        r.gone(MIN * 11 + MIN / 2),
        Some(Event::DeviceOffline { minutes: 10, name: Some(PIXEL.into()), now_using: None, wifi: false })
    );
    assert_eq!(r.gone(MIN * 30), None);
}

#[test]
fn back_after_an_alert_says_so_and_who_is_still_used() {
    let mut r = Rounds::new(LIMIT);
    assert_eq!(r.gone(MIN), None);
    assert_eq!(r.on_emu(MIN * 2), None);
    assert!(matches!(r.on_emu(MIN * 11), Some(Event::DeviceOffline { .. })));
    // found again, the emulator kept (the picking rules keep the device held)
    let both = [emu(), pixel()];
    assert_eq!(
        r.see(MIN * 13 + MIN / 2, LIMIT, Some((&emu(), EMU)), None, &both),
        Some(Event::DeviceOnline { minutes: 12, name: PIXEL.into(), still_using: Some(EMU.into()) })
    );
    assert_eq!(r.see(MIN * 14, LIMIT, Some((&emu(), EMU)), None, &both), None, "once");
    // the emulator is the device under test now: gone while the Pixel is controlled, it is told the same way
    assert_eq!(r.back(MIN * 15), None);
    assert_eq!(
        r.back(MIN * 25),
        Some(Event::DeviceOffline { minutes: 10, name: Some(EMU.into()), now_using: Some(PIXEL.into()), wifi: false })
    );
    // controlled again itself: nothing else is used
    let mut r = Rounds::new(LIMIT);
    assert_eq!(r.gone(MIN), None);
    assert!(matches!(r.gone(MIN * 11), Some(Event::DeviceOffline { .. })));
    assert_eq!(r.back(MIN * 13), Some(Event::DeviceOnline { minutes: 12, name: PIXEL.into(), still_using: None }));
    assert_eq!(r.back(MIN * 14), None);
    assert_eq!(r.gone(MIN * 15), None, "a new time away, counted from now");
}

#[test]
fn back_before_the_limit_says_nothing() {
    let mut r = Rounds::new(LIMIT);
    assert_eq!(r.gone(MIN), None);
    assert_eq!(r.on_emu(MIN * 5), None);
    // found, not controlled: the user's device under test is the emulator from here
    assert_eq!(r.see(MIN * 9, LIMIT, Some((&emu(), EMU)), None, &[emu(), pixel()]), None);
    // the Pixel gone again says nothing: it isn't the device under test any more
    assert_eq!(r.on_emu(MIN * 10), None);
    assert_eq!(r.on_emu(MIN * 30), None);
    // controlled again itself before the limit
    let mut r = Rounds::new(LIMIT);
    assert_eq!(r.gone(MIN), None);
    assert_eq!(r.back(MIN * 10), None);
    assert_eq!(r.back(MIN * 30), None);
}

#[test]
fn a_device_the_user_chose_replaces_the_one_under_test() {
    let mut r = Rounds::new(LIMIT);
    assert_eq!(r.gone(MIN), None);
    // the emulator selected while the Pixel is gone, controlled at once
    let chosen = emu();
    assert_eq!(r.see(MIN * 2, LIMIT, Some((&emu(), EMU)), Some(&chosen), &[emu()]), None);
    assert_eq!(r.see(MIN * 20, LIMIT, Some((&emu(), EMU)), Some(&chosen), &[emu()]), None, "no word of the Pixel");
    // nor once it is back
    assert_eq!(r.see(MIN * 21, LIMIT, Some((&emu(), EMU)), Some(&chosen), &[emu(), pixel()]), None);
    // selected while not found yet: nothing is watched until it is controlled
    let mut r = Rounds::new(LIMIT);
    assert_eq!(r.gone(MIN), None);
    assert_eq!(r.see(MIN * 2, LIMIT, None, Some(&chosen), &[]), None);
    assert_eq!(r.see(MIN * 30, LIMIT, None, Some(&chosen), &[]), None, "no word of the Pixel, nor of no device");
    assert_eq!(r.see(MIN * 31, LIMIT, Some((&emu(), EMU)), Some(&chosen), &[emu()]), None);
    // the emulator is the device under test now
    assert_eq!(r.see(MIN * 32, LIMIT, None, Some(&chosen), &[]), None);
    assert_eq!(
        r.see(MIN * 42, LIMIT, None, Some(&chosen), &[]),
        Some(Event::DeviceOffline { minutes: 10, name: Some(EMU.into()), now_using: None, wifi: false })
    );
}

/// `wifi off` of the phone reached over Wi-Fi alone: its going away is the user's doing, never told; controlled
/// again, it is watched again
#[test]
fn a_device_let_go_of_on_purpose_is_not_told_offline() {
    let mut r = Rounds::new(LIMIT);
    r.watch.let_go(&emu());
    assert_eq!(r.gone(MIN), None);
    assert!(
        matches!(r.gone(MIN * 11 + MIN / 2), Some(Event::DeviceOffline { .. })),
        "another one let go of: still told"
    );
    let mut r = Rounds::new(LIMIT);
    r.watch.let_go(&pixel());
    for m in [1, 11, 30, 60] {
        assert_eq!(r.gone(MIN * m), None, "gone {m} min");
    }
    assert_eq!(r.back(MIN * 61), None, "nor its coming back");
    assert_eq!(r.gone(MIN * 62), None);
    assert_eq!(
        r.gone(MIN * 72 + MIN / 2),
        Some(Event::DeviceOffline { minutes: 10, name: Some(PIXEL.into()), now_using: None, wifi: false }),
        "watched again once controlled again"
    );
}

#[test]
fn a_wifi_phone_gone_is_told_as_one() {
    let t0 = Instant::now();
    let mut watch = OfflineWatch::new(t0);
    let found = |id: &DeviceId| *id == pixel();
    let on_wifi = |id: &DeviceId| *id == pixel();
    let seen = Seen::Uncontrolled { state: None };
    assert_eq!(watch.observe(t0, LIMIT, Some((&pixel(), PIXEL)), None, &found, &on_wifi, &seen), None);
    assert_eq!(watch.observe(t0 + MIN, LIMIT, None, None, &|_| false, &on_wifi, &Seen::Nothing), None);
    assert_eq!(
        watch.observe(t0 + MIN * 11, LIMIT, None, None, &|_| false, &on_wifi, &Seen::Nothing),
        Some(Event::DeviceOffline { minutes: 10, name: Some(PIXEL.into()), now_using: None, wifi: true })
    );
}

#[test]
fn no_device_since_start_alerts_once() {
    let t0 = Instant::now();
    let mut watch = OfflineWatch::new(t0);
    let none = |_: &DeviceId| false;
    assert_eq!(watch.observe(t0 + MIN * 9, LIMIT, None, None, &none, &|_| false, &Seen::Nothing), None);
    assert_eq!(
        watch.observe(t0 + MIN * 10, LIMIT, None, None, &none, &|_| false, &Seen::Nothing),
        Some(Event::DeviceOffline { minutes: 10, name: None, now_using: None, wifi: false })
    );
    assert_eq!(watch.observe(t0 + MIN * 20, LIMIT, None, None, &none, &|_| false, &Seen::Nothing), None, "once");
    let found = |id: &DeviceId| *id == emu();
    assert_eq!(
        watch.observe(t0 + MIN * 25, LIMIT, Some((&emu(), EMU)), None, &found, &|_| false, &Seen::Nothing),
        Some(Event::DeviceOnline { minutes: 25, name: EMU.into(), still_using: None })
    );
    assert_eq!(
        watch.observe(t0 + MIN * 26, LIMIT, Some((&emu(), EMU)), None, &found, &|_| false, &Seen::Nothing),
        None
    );
    // a device in time says nothing
    let mut watch = OfflineWatch::new(t0);
    assert_eq!(watch.observe(t0 + MIN * 9, LIMIT, Some((&emu(), EMU)), None, &found, &|_| false, &Seen::Nothing), None);
}

#[test]
fn devices_none_controlled_are_told_as_such_and_quiet_ones_not_at_all() {
    let t0 = Instant::now();
    let none = |_: &DeviceId| false;
    let held = Seen::Uncontrolled { state: Some("held by x".into()) };
    let mut watch = OfflineWatch::new(t0);
    assert_eq!(watch.observe(t0 + MIN * 9, LIMIT, None, None, &none, &|_| false, &held), None);
    assert_eq!(
        watch.observe(t0 + MIN * 10, LIMIT, None, None, &none, &|_| false, &held),
        Some(Event::Uncontrolled { minutes: 10, state: Some("held by x".into()) })
    );
    // one time without a device, whatever is found: told once
    assert_eq!(watch.observe(t0 + MIN * 11, LIMIT, None, None, &none, &|_| false, &Seen::Nothing), None, "once");
    let found = |id: &DeviceId| *id == emu();
    assert_eq!(
        watch.observe(t0 + MIN * 12, LIMIT, Some((&emu(), EMU)), None, &found, &|_| false, &held),
        Some(Event::DeviceOnline { minutes: 12, name: EMU.into(), still_using: None })
    );
    // quiet: never told, and not spent, so what is found after that is told
    let mut watch = OfflineWatch::new(t0);
    assert_eq!(watch.observe(t0 + MIN * 30, LIMIT, None, None, &none, &|_| false, &Seen::Quiet), None);
    assert_eq!(watch.observe(t0 + MIN * 31, LIMIT, None, None, &none, &|_| false, &Seen::Quiet), None);
    assert_eq!(
        watch.observe(t0 + MIN * 32, LIMIT, None, None, &none, &|_| false, &Seen::Nothing),
        Some(Event::DeviceOffline { minutes: 32, name: None, now_using: None, wifi: false })
    );
    // controlled after a quiet time: nothing to say it is back from
    let mut watch = OfflineWatch::new(t0);
    assert_eq!(watch.observe(t0 + MIN * 30, LIMIT, None, None, &none, &|_| false, &Seen::Quiet), None);
    assert_eq!(watch.observe(t0 + MIN * 31, LIMIT, Some((&emu(), EMU)), None, &found, &|_| false, &Seen::Quiet), None);
}

#[test]
fn zero_limit_never_alerts() {
    let mut r = Rounds::new(Duration::ZERO);
    let off = Duration::ZERO;
    assert_eq!(r.see(MIN, off, None, None, &[]), None);
    assert_eq!(r.see(MIN * 60, off, Some((&emu(), EMU)), None, &[emu()]), None);
    assert_eq!(r.see(MIN * 61, off, Some((&pixel(), PIXEL)), None, &[pixel()]), None);
    let t0 = Instant::now();
    let mut watch = OfflineWatch::new(t0);
    assert_eq!(watch.observe(t0 + MIN * 600, off, None, None, &|_| false, &|_| false, &Seen::Nothing), None);
    // still tracked meanwhile: turned on, the Pixel's time away counts from when it went
    let mut r = Rounds::new(off);
    assert_eq!(r.see(MIN, off, None, None, &[]), None);
    assert_eq!(
        r.see(MIN * 11, LIMIT, None, None, &[]),
        Some(Event::DeviceOffline { minutes: 10, name: Some(PIXEL.into()), now_using: None, wifi: false })
    );
}

#[test]
fn three_failures_in_a_row_make_one_agent_down() {
    let mut w = AgentWatch::default();
    assert_eq!(w.failed("first"), None);
    assert_eq!(w.failed("second"), None);
    assert_eq!(w.failed("third"), Some(Event::AgentDown { why: "third".into() }));
    assert_eq!(w.failed("fourth"), None, "once");
    assert_eq!(w.ready(), Some(Event::AgentBack));
    assert_eq!(w.ready(), None);
    assert_eq!(w, AgentWatch::default());
    // a device of its own: what was counted on the one before is forgotten, and no recovery is told
    assert_eq!((w.failed("a"), w.failed("b"), w.failed("c")), (None, None, Some(Event::AgentDown { why: "c".into() })));
    w.forget();
    assert_eq!(w.ready(), None);
    assert_eq!((w.failed("a"), w.failed("b")), (None, None));
    w.forget();
    assert_eq!(w.failed("a"), None, "counted from one again");
}

#[test]
fn ready_between_failures_starts_the_count_over() {
    let mut w = AgentWatch::default();
    assert_eq!(w.failed("a"), None);
    assert_eq!(w.failed("b"), None);
    assert_eq!(w.ready(), None, "no recovery without the alert");
    assert_eq!(w.failed("c"), None);
    assert_eq!(w.failed("d"), None);
    assert_eq!(w.failed("e"), Some(Event::AgentDown { why: "e".into() }));
}
