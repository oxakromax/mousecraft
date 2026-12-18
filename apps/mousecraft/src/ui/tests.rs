//! Keyboard navigation, driven through a headless window on the demo backend.

use std::cell::RefCell;
use std::rc::Rc;

use gpui::{AppContext, Entity, TestAppContext, VisualTestContext};
use gpui_component::Root;

use super::SettingsView;
use crate::Options;
use crate::strings::Lang;

fn open(cx: &mut TestAppContext) -> (Entity<SettingsView>, &mut VisualTestContext) {
    cx.update(gpui_component::init);
    let slot = Rc::new(RefCell::new(None));
    let out = slot.clone();
    let (_, cx) = cx.add_window_view(move |window, cx| {
        let options = Options {
            demo: true,
            theme: None,
            show: None,
        };
        let view = cx.new(|cx| SettingsView::new(&options, Lang::En, window, cx));
        *out.borrow_mut() = Some(view.clone());
        Root::new(view, window, cx)
    });
    cx.run_until_parked();
    let view = slot.borrow().clone().expect("view");
    (view, cx)
}

#[gpui::test]
fn tab_walks_through_controls(cx: &mut TestAppContext) {
    let (_, cx) = open(cx);
    let mut seen = Vec::new();
    for _ in 0..6 {
        cx.simulate_keystrokes("tab");
        let focused = cx.update(|window, cx| window.focused(cx));
        let focused = focused.expect("something is focused");
        assert!(!seen.contains(&focused), "Tab revisited a control");
        seen.push(focused);
    }
    cx.simulate_keystrokes("shift-tab");
    let back = cx.update(|window, cx| window.focused(cx));
    assert_eq!(back.as_ref(), Some(&seen[4]));
}

#[gpui::test]
fn escape_closes_the_new_profile_panel(cx: &mut TestAppContext) {
    let (view, cx) = open(cx);
    cx.update(|window, cx| view.update(cx, |view, cx| view.open_new_profile(window, cx)));
    cx.run_until_parked();
    cx.simulate_keystrokes("escape");
    assert!(view.read_with(cx, |view, _| view.new_profile.is_none()));
}

#[gpui::test]
fn enter_and_space_activate_the_focused_control(cx: &mut TestAppContext) {
    let (view, cx) = open(cx);
    let paused = |cx: &mut VisualTestContext| {
        view.read_with(cx, |view, _| view.status.as_ref().is_some_and(|s| s.paused))
    };
    // The first Tab stop is the Pause switch.
    cx.simulate_keystrokes("tab");
    for (key, expected) in [("space", true), ("enter", false)] {
        // A keyboard click fires on release.
        cx.simulate_keystrokes(key);
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse(key).expect("keystroke"),
        });
        cx.run_until_parked();
        assert_eq!(paused(cx), expected, "after {key}");
    }
}
