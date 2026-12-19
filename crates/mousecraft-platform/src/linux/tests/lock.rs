//! Session lock: stopping macros without giving up the grabs.

use std::collections::HashMap;

use zbus::zvariant::OwnedValue;

use super::*;
use crate::linux::SharedLogindSink;
use crate::linux::logind::{SessionChanges, parse_changes};

/// Deliver one `PropertiesChanged` map through the logind sink and the loop.
fn signal(rig: &mut Rig, props: &[(&str, bool)]) {
    let changed: HashMap<String, OwnedValue> = props
        .iter()
        .map(|(name, value)| ((*name).to_string(), OwnedValue::from(*value)))
        .collect();
    let sink = SharedLogindSink {
        shared: rig.backend.shared.clone(),
    };
    parse_changes(&changed).report(&sink);
    rig.backend.handle_shared_actions();
}

#[test]
fn locking_stops_macros_once_and_keeps_the_grab() {
    let mut rig = Rig::new();
    let fake = rig.add(1, HI);
    rig.state.lock().unwrap().macro_releases = vec![out_key(Key::A, false)];

    signal(&mut rig, &[("LockedHint", false)]);
    assert_eq!(rig.state.lock().unwrap().stops, 0);

    signal(&mut rig, &[("LockedHint", true)]);
    assert_eq!(rig.state.lock().unwrap().stops, 1);
    assert_eq!(rig.keyboard(), [(KeyCode::KEY_A.0, 0)]);
    assert!(fake.borrow().grabbed);
    assert_eq!(rig.backend.devices.len(), 1);

    rig.frame(0, &[rel(RelativeAxisCode::REL_X, 2)]);
    assert_eq!(
        rig.clone_frames(1),
        vec![vec![rel(RelativeAxisCode::REL_X, 2)]]
    );
}

#[test]
fn repeated_locked_and_unlock_do_not_stop_again() {
    let mut rig = Rig::new();
    let fake = rig.add(1, HI);
    rig.state.lock().unwrap().macro_releases = vec![out_key(Key::A, false)];
    signal(&mut rig, &[("LockedHint", true)]);
    assert_eq!(rig.state.lock().unwrap().stops, 1);

    rig.state.lock().unwrap().macro_releases = vec![out_key(Key::B, false)];
    signal(&mut rig, &[("LockedHint", true)]);
    signal(&mut rig, &[("LockedHint", true)]);
    assert_eq!(rig.state.lock().unwrap().stops, 1);
    assert_eq!(rig.keyboard(), [(KeyCode::KEY_A.0, 0)]);

    signal(&mut rig, &[("LockedHint", false)]);
    assert_eq!(rig.state.lock().unwrap().stops, 1);
    assert!(fake.borrow().grabbed);
}

#[test]
fn active_and_locked_in_one_signal_are_both_handled() {
    let mut rig = Rig::new();
    let fake = rig.add(1, HI);
    rig.state.lock().unwrap().macro_releases = vec![out_key(Key::A, false)];
    signal(&mut rig, &[("Active", false), ("LockedHint", true)]);

    let stops = rig.state.lock().unwrap().stops;
    assert!((1..=2).contains(&stops), "stops={stops}");
    assert_eq!(rig.keyboard(), [(KeyCode::KEY_A.0, 0)]);
    assert!(!fake.borrow().grabbed);
    assert!(rig.backend.devices.is_empty());
    assert!(!rig.backend.session_active);
    assert!(rig.backend.session_locked);
}

#[test]
fn parse_signal_handles_each_property_independently() {
    let map = |props: &[(&str, bool)]| -> HashMap<String, OwnedValue> {
        props
            .iter()
            .map(|(name, value)| ((*name).to_string(), OwnedValue::from(*value)))
            .collect()
    };

    assert_eq!(
        parse_changes(&map(&[("LockedHint", true)])),
        SessionChanges {
            active: None,
            locked: Some(true),
        }
    );
    assert_eq!(
        parse_changes(&map(&[("Active", false)])),
        SessionChanges {
            active: Some(false),
            locked: None,
        }
    );
    assert_eq!(
        parse_changes(&map(&[("Active", true), ("LockedHint", false)])),
        SessionChanges {
            active: Some(true),
            locked: Some(false),
        }
    );
    assert_eq!(
        parse_changes(&map(&[])),
        SessionChanges {
            active: None,
            locked: None,
        }
    );
}
