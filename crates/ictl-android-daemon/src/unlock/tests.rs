//! What the end of a PIN's unlock tells ([`after_pin`]): auto-unlock turned off is pushed for the alerts, nothing else

use std::time::Instant;

use ictl_android::identity::DeviceId;

use super::*;
use crate::dispatch::tests::{EMULATOR, Rig, device, rig};
use crate::notify::Event;

/// What `out` left in the alerts' outbox
async fn pushed(r: &Rig, out: PinOutcome, flag: &DeviceFlag) -> Vec<Event> {
    let mut g = r.d.inner.lock().await;
    let _ = after_pin(&mut g, out, flag, Instant::now());
    g.alerts.take()
}

#[tokio::test]
async fn a_wrong_pin_pushes_unlock_disabled() {
    let r = rig(device()).await;
    let flag = Secrets::new(&r.d.cfg.root).flag(&DeviceId::parse(EMULATOR).unwrap());
    assert_eq!(pushed(&r, PinOutcome::Wrong, &flag).await, [Event::UnlockDisabled]);
    // no record: auto-unlock is still on, and nothing was submitted for sure
    for out in [
        PinOutcome::Unsure("t".into()),
        PinOutcome::NotTried("t".into()),
        PinOutcome::NotSubmitted("t".into()),
        PinOutcome::Unlocked,
    ] {
        assert_eq!(pushed(&r, out, &flag).await, [], "without the record");
    }
    // the record written before the doubt stays: auto-unlock is off now
    flag.disable("t").unwrap();
    assert_eq!(pushed(&r, PinOutcome::Unsure("t".into()), &flag).await, [Event::UnlockDisabled]);
    assert_eq!(pushed(&r, PinOutcome::Wrong, &flag).await, [Event::UnlockDisabled]);
}
