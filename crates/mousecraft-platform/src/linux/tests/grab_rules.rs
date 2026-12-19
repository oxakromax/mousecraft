//! Grab deferral and eligibility rules.

use super::*;

#[test]
fn a_combined_mouse_with_a_held_key_waits_for_its_release() {
    let mut rig = Rig::new();
    let fake = rig.plug(
        1,
        Fake {
            keys_down: vec![KeyCode::KEY_LEFTCTRL.0],
            ..Default::default()
        },
    );
    {
        let mut candidates = rig.world.candidates.borrow_mut();
        candidates[0].traits.udev_keyboard = true;
        candidates[0].traits.allowed_combined = true;
    }
    rig.reconcile();
    assert_eq!(rig.count("event1 clone"), 0);
    assert!(!fake.borrow().grabbed);

    fake.borrow_mut().keys_down.clear();
    rig.backend.handle_pending_readable(1);
    assert_eq!(rig.count("event1 clone"), 1);
    assert!(fake.borrow().grabbed);
}

#[test]
fn a_key_pressed_before_a_key_node_grab_defers_it() {
    let mut rig = Rig::new();
    rig.set_wants_keys(true);
    let fake = rig.plug_key_node(
        1,
        Fake {
            keys_after_grab: Some(vec![KeyCode::KEY_A.0]),
            ..Default::default()
        },
    );
    rig.reconcile();
    assert_eq!(rig.count("event1 clone"), 0);
    assert_eq!(rig.count("event1 ungrab"), 1);
    assert!(!fake.borrow().grabbed);
    assert_eq!(rig.backend.pending_grabs.len(), 1);
}

#[test]
fn a_key_node_waits_until_both_held_keys_are_released() {
    let mut rig = Rig::new();
    rig.set_wants_keys(true);
    let fake = rig.plug_key_node(
        1,
        Fake {
            keys_down: vec![KeyCode::KEY_A.0, KeyCode::KEY_B.0],
            ..Default::default()
        },
    );
    rig.reconcile();
    assert_eq!(rig.count("event1 clone"), 0);
    assert_eq!(rig.backend.pending_grabs.len(), 1);
    let pending_id = rig.backend.pending_grabs[0].id;

    fake.borrow_mut()
        .keys_down
        .retain(|code| *code != KeyCode::KEY_A.0);
    rig.backend.handle_pending_readable(pending_id);
    assert_eq!(rig.count("event1 clone"), 0);
    assert_eq!(rig.backend.pending_grabs.len(), 1);
    assert_eq!(rig.backend.pending_grabs[0].id, pending_id);
    assert_eq!(rig.count("event1 grab"), 1);
    assert_eq!(rig.count("event1 ungrab"), 1);

    fake.borrow_mut().keys_down.clear();
    rig.backend.handle_pending_readable(pending_id);
    assert_eq!(rig.count("event1 clone"), 1);
    assert!(fake.borrow().grabbed);
    assert!(rig.backend.pending_grabs.is_empty());
}

#[test]
fn rewanting_a_key_node_mid_press_keeps_it_grabbed_after_the_release() {
    let mut rig = Rig::new();
    rig.set_wants_keys(true);
    let fake = rig.plug_key_node(1, Fake::default());
    rig.reconcile();
    consume_keys(&rig);
    rig.frame(0, &[key(KeyCode::KEY_F13, 1)]);
    assert!(fake.borrow().grabbed);

    rig.state.lock().unwrap().wants = false;
    rig.set_wants_keys(false);
    assert!(fake.borrow().grabbed);
    assert_eq!(rig.backend.devices.len(), 1);

    rig.state.lock().unwrap().wants = true;
    rig.set_wants_keys(true);
    assert!(fake.borrow().grabbed);
    assert_eq!(rig.backend.devices.len(), 1);

    fake.borrow_mut()
        .reads
        .push_back(vec![key(KeyCode::KEY_F13, 0), syn()]);
    rig.backend.handle_device_readable(0);
    assert!(fake.borrow().grabbed);
    assert_eq!(rig.backend.devices.len(), 1);
    assert_eq!(rig.count("event1 ungrab"), 0);
}

#[test]
fn eligibility_table_covers_mouse_keyboard_mouse_keys_and_allowed_combined() {
    use super::super::translate::{Eligibility, device_eligibility};
    for mouse in [false, true] {
        for keyboard in [false, true] {
            for mouse_keys in [false, true] {
                for allowed_combined in [false, true] {
                    let traits = DeviceTraits {
                        udev_mouse: mouse,
                        udev_keyboard: keyboard,
                        mouse_keys,
                        allowed_combined,
                        relative_pointer: mouse,
                        ..Default::default()
                    };
                    let expected = match (mouse, keyboard, mouse_keys, allowed_combined) {
                        (true, false, _, _) => Eligibility::Eligible,
                        (true, true, _, true) => Eligibility::Eligible,
                        (true, true, _, false) => Eligibility::CombinedNotAllowed,
                        (false, true, true, _) => Eligibility::KeyNode,
                        _ => Eligibility::NotAMouse,
                    };
                    assert_eq!(
                        device_eligibility(traits),
                        expected,
                        "mouse={mouse} keyboard={keyboard} mouse_keys={mouse_keys} \
                         allowed_combined={allowed_combined}"
                    );
                }
            }
        }
    }
}
