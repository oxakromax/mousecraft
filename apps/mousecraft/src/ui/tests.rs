//! Keyboard navigation, driven through a headless window on the demo backend.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui::{AppContext, Entity, Focusable, Keystroke, TestAppContext, VisualTestContext};
use gpui_component::Root;
use mousecraft_core::config::Action;
use mousecraft_core::{AppInfo, Button, Config, Key};
use mousecraft_ipc::Status;

use super::widgets::WidgetId;
use super::{KeyTarget, SLOW, SettingsView};
use crate::Options;
use crate::backend::demo::DemoBackend;
use crate::backend::{Backend, BackendError, BackendKind, Result, Session, lock};
use crate::model::ScrollField;
use crate::strings::Lang;

/// The demo backend, with calls that can be made to fail.
struct Broken {
    inner: DemoBackend,
    panic_on_save: bool,
    fail_pause: bool,
}

impl Backend for Broken {
    fn kind(&self) -> BackendKind {
        BackendKind::Demo
    }
    fn load(&mut self) -> Result<Config> {
        self.inner.load()
    }
    fn save(&mut self, config: &Config) -> Result<()> {
        assert!(!self.panic_on_save, "boom");
        self.inner.save(config)
    }
    fn status(&mut self) -> Result<Option<Status>> {
        self.inner.status()
    }
    fn set_paused(&mut self, paused: bool) -> Result<()> {
        if self.fail_pause {
            return Err(BackendError::NotRunning);
        }
        self.inner.set_paused(paused)
    }
    fn recent_apps(&mut self) -> Result<Vec<AppInfo>> {
        self.inner.recent_apps()
    }
    fn capture_button(&mut self, timeout_ms: u32) -> Result<Option<Button>> {
        self.inner.capture_button(timeout_ms)
    }
}

fn break_backend(
    view: &Entity<SettingsView>,
    cx: &mut VisualTestContext,
    panic_on_save: bool,
    fail_pause: bool,
) {
    let session = Session::with(Box::new(Broken {
        inner: DemoBackend::new(),
        panic_on_save,
        fail_pause,
    }));
    view.update(cx, |view, _| view.session = Arc::new(Mutex::new(session)));
}

fn rename_layer(view: &Entity<SettingsView>, cx: &mut VisualTestContext, name: &str) {
    view.update(cx, |view, cx| {
        view.edit(cx, |e| e.profile_mut().layers[0].name = name.into());
    });
}

fn saved_name(view: &Entity<SettingsView>, cx: &mut VisualTestContext) -> String {
    view.read_with(cx, |view, _| {
        let config = lock(&view.session).backend().load().expect("config");
        config.profiles[0].layers[0].name.clone()
    })
}

fn open(cx: &mut TestAppContext) -> (Entity<SettingsView>, &mut VisualTestContext) {
    cx.update(gpui_component::init);
    let slot = Rc::new(RefCell::new(None));
    let out = slot.clone();
    let (_, cx) = cx.add_window_view(move |window, cx| {
        let options = Options {
            demo: true,
            theme: None,
            show: None,
            start_daemon: false,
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

#[gpui::test]
fn apply_saves_the_draft_and_revert_discards_it(cx: &mut TestAppContext) {
    let (view, cx) = open(cx);
    rename_layer(&view, cx, "Applied");
    cx.update(|window, cx| view.update(cx, |view, cx| view.apply(window, cx)));
    cx.run_until_parked();
    assert_eq!(saved_name(&view, cx), "Applied");
    assert!(view.read_with(cx, |v, _| !v.applying
        && !v.editor.as_ref().unwrap().is_dirty()));

    rename_layer(&view, cx, "Discarded");
    view.update(cx, |view, cx| view.revert(cx));
    cx.run_until_parked();
    view.read_with(cx, |v, _| {
        let editor = v.editor.as_ref().unwrap();
        assert_eq!(editor.draft.profiles[0].layers[0].name, "Applied");
        assert!(!editor.is_dirty());
    });
}

#[gpui::test]
fn a_panicking_backend_is_reported_and_the_window_survives(cx: &mut TestAppContext) {
    let (view, cx) = open(cx);
    break_backend(&view, cx, true, false);
    rename_layer(&view, cx, "Unsaved");
    cx.update(|window, cx| view.update(cx, |view, cx| view.apply(window, cx)));
    cx.run_until_parked();
    view.read_with(cx, |v, _| {
        let message = v.message.as_ref().expect("message");
        assert!(message.error && message.text.contains("boom"));
        assert!(!v.applying && v.editor.as_ref().unwrap().is_dirty());
    });
    // The session is still usable.
    assert_eq!(saved_name(&view, cx), "");
}

#[gpui::test]
fn pause_waits_for_the_daemon(cx: &mut TestAppContext) {
    let (view, cx) = open(cx);
    let state = |cx: &mut VisualTestContext| {
        view.read_with(cx, |v, _| {
            (v.pause_pending, v.status.as_ref().unwrap().paused)
        })
    };
    cx.update(|window, cx| view.update(cx, |view, cx| view.set_paused(true, window, cx)));
    assert_eq!(state(cx), (Some(true), false));
    cx.run_until_parked();
    assert_eq!(state(cx), (None, true));

    break_backend(&view, cx, false, true);
    cx.update(|window, cx| view.update(cx, |view, cx| view.set_paused(false, window, cx)));
    cx.run_until_parked();
    assert_eq!(state(cx), (None, true));
    assert!(view.read_with(cx, |v, _| v.message.as_ref().is_some_and(|m| m.error)));
}

#[gpui::test]
fn a_slow_call_shows_as_not_responding(cx: &mut TestAppContext) {
    let (view, cx) = open(cx);
    let watch = cx.update(|window, cx| view.update(cx, |view, cx| view.watch(SLOW, window, cx)));
    cx.executor().advance_clock(SLOW + Duration::from_millis(1));
    cx.run_until_parked();
    assert_eq!(view.read_with(cx, |v, _| v.overdue), 1);
    view.update(cx, |view, _| view.settle(watch));
    assert_eq!(view.read_with(cx, |v, _| v.overdue), 0);
}

const TARGET: KeyTarget = KeyTarget {
    button: Button::Middle,
    step: None,
};

fn record(
    view: &Entity<SettingsView>,
    cx: &mut VisualTestContext,
    keystroke: &'static str,
    shift: bool,
) {
    let keystroke = Keystroke::parse(keystroke).expect("keystroke");
    view.update(cx, |view, cx| view.record(&keystroke, shift, false, cx));
}

#[gpui::test]
fn recording_keys(cx: &mut TestAppContext) {
    let (view, cx) = open(cx);
    view.update(cx, |view, cx| {
        view.edit(cx, |e| {
            e.set_action_kind(TARGET.button, crate::model::ActionKind::Keys)
        });
        view.start_recording(TARGET, cx);
    });
    let keys = |cx: &mut VisualTestContext| {
        view.read_with(cx, |v, _| {
            match v.editor.as_ref().unwrap().action(TARGET.button) {
                Some(Action::Keys { keys, .. }) => keys.clone(),
                other => panic!("{other:?}"),
            }
        })
    };
    // A key that cannot be recorded says so and keeps listening.
    record(&view, cx, "+", false);
    view.read_with(cx, |v, _| {
        assert!(v.unrecordable && v.recording == Some(TARGET));
    });
    record(&view, cx, "ctrl-!", true);
    assert_eq!(keys(cx), [Key::Ctrl, Key::Shift, Key::Digit1]);

    view.update(cx, |view, cx| view.start_recording(TARGET, cx));
    record(&view, cx, "escape", false);
    assert!(view.read_with(cx, |v, _| v.recording.is_none()));
    assert_eq!(keys(cx), [Key::Ctrl, Key::Shift, Key::Digit1]);

    // The interceptor path, with real modifiers.
    view.update(cx, |view, cx| view.start_recording(TARGET, cx));
    cx.simulate_keystrokes("alt-shift-tab");
    assert_eq!(keys(cx), [Key::Alt, Key::Shift, Key::Tab]);
}

#[gpui::test]
fn recording_stops_when_attention_moves_away(cx: &mut TestAppContext) {
    let (view, cx) = open(cx);
    let start = |cx: &mut VisualTestContext| {
        view.update(cx, |view, cx| view.start_recording(TARGET, cx));
        cx.run_until_parked();
    };
    let recording = |cx: &mut VisualTestContext| view.read_with(cx, |v, _| v.recording.is_some());

    start(cx);
    cx.simulate_click(gpui::point(gpui::px(2.), gpui::px(2.)), Default::default());
    assert!(!recording(cx));

    start(cx);
    cx.update(|window, cx| view.update(cx, |view, cx| view.open_new_profile(window, cx)));
    assert!(!recording(cx));

    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    start(cx);
    cx.deactivate_window();
    cx.run_until_parked();
    assert!(!recording(cx));
}

#[gpui::test]
fn typing_in_a_number_field(cx: &mut TestAppContext) {
    let (view, cx) = open(cx);
    let button = Button::Back;
    let id = WidgetId::ScrollNumber(button, ScrollField::Speed);
    let speeds = |cx: &mut VisualTestContext| {
        view.read_with(cx, |v, _| {
            let action = v.editor.as_ref().unwrap().action(button).unwrap();
            (
                ScrollField::Speed.get(action).unwrap(),
                ScrollField::MaxSpeed.get(action).unwrap(),
                v.widgets.invalid.contains(&id),
                v.can_apply(),
            )
        })
    };
    let input = cx.update(|window, cx| {
        view.update(cx, |view, cx| {
            view.input(id, "", "", window, cx, |_, _, _| {})
        })
    });
    cx.update(|window, cx| input.focus_handle(cx).focus(window, cx));
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("750");
    let (speed, max_speed, invalid, can_apply) = speeds(cx);
    assert_eq!((speed, max_speed, invalid), (750.0, 750.0, false));
    assert!(can_apply);

    cx.simulate_input("x");
    let (speed, _, invalid, can_apply) = speeds(cx);
    assert_eq!((speed, invalid, can_apply), (750.0, true, false));
}

#[gpui::test]
fn overwriting_an_invalid_file_asks_and_keeps_a_copy(cx: &mut TestAppContext) {
    let dir = std::env::temp_dir().join(format!("mousecraft-ui-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let path = dir.join("config.toml");
    std::fs::write(&path, "not a config").expect("write");

    let (view, cx) = open(cx);
    view.update(cx, |view, _| {
        view.config_path = path.clone();
        view.status.as_mut().expect("status").config_error = Some("broken".into());
    });
    rename_layer(&view, cx, "Changed");

    cx.update(|window, cx| view.update(cx, |view, cx| view.apply(window, cx)));
    cx.run_until_parked();
    assert!(view.read_with(cx, |view, _| view.confirm_overwrite));
    assert_ne!(saved_name(&view, cx), "Changed");
    assert!(!path.with_extension("toml.bak").exists());

    cx.update(|window, cx| view.update(cx, |view, cx| view.overwrite(window, cx)));
    cx.run_until_parked();
    assert_eq!(saved_name(&view, cx), "Changed");
    let copy = std::fs::read_to_string(path.with_extension("toml.bak"));
    assert_eq!(copy.expect("backup"), "not a config");
    std::fs::remove_dir_all(dir).expect("clean up");
}

#[gpui::test]
fn an_invalid_draft_cannot_be_applied(cx: &mut TestAppContext) {
    let (view, cx) = open(cx);
    rename_layer(&view, cx, "Changed");
    assert!(view.read_with(cx, |view, _| view.can_apply()));
    view.update(cx, |view, cx| {
        view.edit(cx, |e| e.profile_mut().name = String::new());
    });
    assert!(!view.read_with(cx, |view, _| view.can_apply()));
}
