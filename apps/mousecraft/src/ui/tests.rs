//! Keyboard navigation, driven through a headless window on the demo backend.

use std::cell::RefCell;
use std::io;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui::{
    AppContext, Entity, Focusable, Keystroke, MouseButton, TestAppContext, VisualTestContext,
};
use gpui_component::Root;
use mousecraft_core::config::{Action, KeyMode, Playback, ScrollDirection, SequenceStep};
use mousecraft_core::{AppInfo, Button, Config, Key};
use mousecraft_ipc::Status;

use super::widgets::WidgetId;
use super::{KeyTarget, SLOW, SettingsView};
use crate::Options;
use crate::backend::demo::DemoBackend;
use crate::backend::{Backend, BackendError, BackendKind, Link, Result, Risk, Session, lock};
use crate::model::presets::Preset;
use crate::model::{ActionKind, Place, ScrollField, StepEdit, default_scroll};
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
    open_lang(cx, Lang::En)
}

fn open_lang(
    cx: &mut TestAppContext,
    lang: Lang,
) -> (Entity<SettingsView>, &mut VisualTestContext) {
    cx.update(gpui_component::init);
    let slot = Rc::new(RefCell::new(None));
    let out = slot.clone();
    let (_, cx) = cx.add_window_view(move |window, cx| {
        let options = Options {
            demo: true,
            ..Options::default()
        };
        let view = cx.new(|cx| SettingsView::new(&options, lang, window, cx));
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
        view.config_path = Some(path.clone());
        view.status.as_mut().expect("status").config_error = Some("broken".into());
    });
    rename_layer(&view, cx, "Changed");

    cx.update(|window, cx| view.update(cx, |view, cx| view.apply(window, cx)));
    cx.run_until_parked();
    assert_eq!(
        view.read_with(cx, |view, _| view.confirm_overwrite),
        Some(Risk::Invalid)
    );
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

/// A daemon that loaded `path` when it started and never reads it again.
#[derive(Clone)]
struct FakeDaemon {
    path: PathBuf,
    config: Arc<Mutex<Config>>,
}

impl Backend for FakeDaemon {
    fn kind(&self) -> BackendKind {
        BackendKind::Ipc
    }
    fn load(&mut self) -> Result<Config> {
        Ok(self.config.lock().expect("lock").clone())
    }
    fn save(&mut self, config: &Config) -> Result<()> {
        config.save(&self.path).expect("save");
        *self.config.lock().expect("lock") = config.clone();
        Ok(())
    }
    fn status(&mut self) -> Result<Option<Status>> {
        DemoBackend::new().status()
    }
    fn set_paused(&mut self, _: bool) -> Result<()> {
        Ok(())
    }
    fn recent_apps(&mut self) -> Result<Vec<AppInfo>> {
        Ok(Vec::new())
    }
    fn capture_button(&mut self, _: u32) -> Result<Option<Button>> {
        Ok(None)
    }
}

/// A directory of its own with a default config file in it.
fn config_dir(name: &str) -> (PathBuf, PathBuf) {
    let dir = std::env::temp_dir().join(format!("mousecraft-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let path = dir.join("config.toml");
    Config::default().save(&path).expect("save");
    (dir, path)
}

/// Point the window at the file at `path`, as when it starts with no daemon.
fn use_file(
    view: &Entity<SettingsView>,
    cx: &mut VisualTestContext,
    path: &std::path::Path,
    dial: impl Fn() -> io::Result<Box<dyn Backend>> + Send + 'static,
) {
    let session = Session::file(path.to_path_buf(), Box::new(dial));
    cx.update(|window, cx| {
        view.update(cx, |view, cx| {
            view.session = Arc::new(Mutex::new(session));
            view.config_path = Some(path.to_path_buf());
            view.editor = None;
            view.status = None;
            view.reset_widgets();
            view.refresh(window, cx);
        })
    });
    cx.run_until_parked();
}

fn no_daemon() -> io::Result<Box<dyn Backend>> {
    Err(io::ErrorKind::NotFound.into())
}

fn apply(view: &Entity<SettingsView>, cx: &mut VisualTestContext) {
    cx.update(|window, cx| view.update(cx, |view, cx| view.apply(window, cx)));
    cx.run_until_parked();
}

fn file_name(path: &std::path::Path) -> String {
    let config = Config::load(path).expect("config");
    config.profiles[0].layers[0].name.clone()
}

#[gpui::test]
fn a_daemon_that_came_up_unnoticed_gets_the_change(cx: &mut TestAppContext) {
    let (dir, path) = config_dir("came-up");
    let daemon = FakeDaemon {
        path: path.clone(),
        config: Arc::new(Mutex::new(Config::load(&path).expect("config"))),
    };
    let up = Arc::new(AtomicBool::new(false));

    let (view, cx) = open(cx);
    let (dialed, listening) = (daemon.clone(), up.clone());
    use_file(&view, cx, &path, move || {
        if listening.load(Ordering::SeqCst) {
            Ok(Box::new(dialed.clone()))
        } else {
            no_daemon()
        }
    });
    rename_layer(&view, cx, "Edited");
    // It starts now, before the monitor notices.
    up.store(true, Ordering::SeqCst);
    apply(&view, cx);
    cx.update(|window, cx| view.update(cx, |view, cx| view.on_link(Link::Up, window, cx)));
    cx.run_until_parked();

    view.read_with(cx, |v, _| {
        let editor = v.editor.as_ref().expect("editor");
        assert_eq!(editor.draft.profiles[0].layers[0].name, "Edited");
        assert!(!editor.is_dirty() && !v.conflict);
        assert_eq!(v.kind, Some(BackendKind::Ipc));
    });
    let held = daemon.config.lock().expect("lock").clone();
    assert_eq!(held.profiles[0].layers[0].name, "Edited");
    assert_eq!(file_name(&path), "Edited");
    std::fs::remove_dir_all(dir).expect("clean up");
}

#[gpui::test]
fn nothing_is_written_behind_a_daemon_that_does_not_answer(cx: &mut TestAppContext) {
    let (dir, path) = config_dir("hung");
    let (view, cx) = open(cx);
    use_file(&view, cx, &path, || Err(io::ErrorKind::TimedOut.into()));
    rename_layer(&view, cx, "Edited");
    apply(&view, cx);
    view.read_with(cx, |v, _| {
        assert!(v.message.as_ref().is_some_and(|m| m.error));
        assert!(v.editor.as_ref().expect("editor").is_dirty());
    });
    assert_eq!(file_name(&path), "Layer 1");
    std::fs::remove_dir_all(dir).expect("clean up");
}

#[gpui::test]
fn a_hand_edit_is_not_overwritten_silently(cx: &mut TestAppContext) {
    let (dir, path) = config_dir("hand-edit");
    let (view, cx) = open(cx);
    use_file(&view, cx, &path, no_daemon);
    rename_layer(&view, cx, "Mine");
    let mut theirs = Config::default();
    theirs.profiles[0].layers[0].name = "Theirs".into();
    theirs.save(&path).expect("save");

    apply(&view, cx);
    assert_eq!(
        view.read_with(cx, |v, _| v.confirm_overwrite),
        Some(Risk::Changed)
    );
    assert_eq!(file_name(&path), "Theirs");

    cx.update(|window, cx| view.update(cx, |view, cx| view.overwrite(window, cx)));
    cx.run_until_parked();
    assert_eq!(file_name(&path), "Mine");
    assert_eq!(file_name(&path.with_extension("toml.bak")), "Theirs");
    std::fs::remove_dir_all(dir).expect("clean up");
}

#[gpui::test]
fn an_invalid_file_that_cannot_be_copied_is_not_overwritten(cx: &mut TestAppContext) {
    let (view, cx) = open(cx);
    // The daemon rejects its file, and there is none where the window looks.
    let path = std::env::temp_dir().join("mousecraft-no-such-dir/config.toml");
    view.update(cx, |view, _| {
        view.config_path = Some(path);
        view.status.as_mut().expect("status").config_error = Some("broken".into());
    });
    rename_layer(&view, cx, "Changed");
    apply(&view, cx);
    cx.update(|window, cx| view.update(cx, |view, cx| view.overwrite(window, cx)));
    cx.run_until_parked();
    view.read_with(cx, |v, _| {
        let message = v.message.as_ref().expect("message");
        assert!(message.error && message.text.contains("no copy"));
    });
    assert_eq!(saved_name(&view, cx), "");
}

#[gpui::test]
fn taking_the_left_click_away_asks_first(cx: &mut TestAppContext) {
    let (view, cx) = open(cx);
    let set = |cx: &mut VisualTestContext, kind| {
        view.update(cx, |view, cx| {
            view.edit(cx, |e| e.set_action_kind(Button::Left, kind));
        });
    };
    let state = |cx: &mut VisualTestContext| {
        view.read_with(cx, |v, _| {
            let editor = v.editor.as_ref().expect("editor");
            (
                v.left_change.is_some(),
                v.can_apply(),
                editor.action(Button::Left).cloned(),
            )
        })
    };
    let original = state(cx).2;

    set(cx, ActionKind::PassThrough);
    assert!(!state(cx).0);
    set(cx, ActionKind::Disabled);
    assert_eq!(state(cx), (true, false, Some(Action::Disabled)));
    view.update(cx, |view, cx| view.undo_left(cx));
    assert_eq!(state(cx).2, Some(Action::Default));
    assert!(!state(cx).0 && original != Some(Action::Disabled));

    set(cx, ActionKind::Disabled);
    view.update(cx, |view, cx| view.keep_left(cx));
    assert_eq!(state(cx), (false, true, Some(Action::Disabled)));
}

#[gpui::test]
fn values_beyond_the_sliders_are_kept(cx: &mut TestAppContext) {
    let (dir, path) = config_dir("sliders");
    let mut config = Config::default();
    let mut scroll = default_scroll(ScrollDirection::Down);
    let beyond = [
        (ScrollField::Speed, 850.0),
        (ScrollField::MaxSpeed, 990.0),
        (ScrollField::Acceleration, 9999.0),
        (ScrollField::Inertia, 4999.0),
    ];
    for (field, value) in beyond {
        assert!(value > f64::from(field.slider_range().1));
        field.set_typed(&mut scroll, value);
    }
    config.profiles[0].layers[0]
        .bindings
        .insert(Button::Back, scroll);
    config.save(&path).expect("save");

    let (view, cx) = open(cx);
    use_file(&view, cx, &path, no_daemon);
    // Frames create the sliders and then keep them in step.
    for _ in 0..2 {
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
    }
    view.read_with(cx, |v, _| {
        assert!(
            v.widgets
                .has_slider(WidgetId::Scroll(Button::Back, ScrollField::Speed))
        );
        assert!(!v.editor.as_ref().expect("editor").is_dirty());
    });
    rename_layer(&view, cx, "Edited");
    apply(&view, cx);
    let mut saved = Config::load(&path).expect("config");
    saved.profiles[0].layers[0].name.clear();
    config.profiles[0].layers[0].name.clear();
    assert_eq!(saved, config);
    std::fs::remove_dir_all(dir).expect("clean up");
}

fn draw(cx: &mut VisualTestContext) {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
}

fn rows(view: &Entity<SettingsView>, cx: &mut VisualTestContext) -> Vec<Button> {
    view.read_with(cx, |v, _| {
        v.editor.as_ref().unwrap().visible_buttons(&v.added)
    })
}

fn steps(view: &Entity<SettingsView>, cx: &mut VisualTestContext) -> Vec<SequenceStep> {
    view.read_with(cx, |v, _| v.steps(MACRO).expect("a macro").to_vec())
}

/// The button the demo binds a macro to.
const MACRO: Button = Button::Middle;

/// An empty macro on [`MACRO`], with the recorder listening.
fn record_macro(view: &Entity<SettingsView>, cx: &mut VisualTestContext) {
    view.update(cx, |view, cx| {
        view.edit(cx, |e| {
            e.set_action(
                MACRO,
                Some(Action::Sequence {
                    steps: Vec::new(),
                    playback: Playback::Once,
                    times: 1,
                    gap_ms: 0,
                }),
            )
        });
        view.record_timing = false;
    });
    cx.update(|window, cx| view.update(cx, |view, cx| view.open_recorder(MACRO, window, cx)));
    draw(cx);
}

fn press(cx: &mut VisualTestContext, key: &'static str) {
    cx.simulate_keystrokes(key);
    cx.simulate_event(gpui::KeyUpEvent {
        keystroke: Keystroke::parse(key).expect("keystroke"),
    });
}

fn stop(view: &Entity<SettingsView>, cx: &mut VisualTestContext) {
    cx.update(|window, cx| view.update(cx, |view, cx| view.finish_recording(window, cx)));
    draw(cx);
}

#[gpui::test]
fn a_button_added_from_the_panel_keeps_its_row(cx: &mut TestAppContext) {
    let (view, cx) = open(cx);
    let f14 = Button::Key(Key::F14);
    assert!(rows(&view, cx).contains(&Button::Key(Key::F13)));
    assert!(!rows(&view, cx).contains(&f14));

    cx.update(|window, cx| view.update(cx, |view, cx| view.open_add_button(window, cx)));
    draw(cx);
    cx.simulate_input("f14");
    cx.simulate_keystrokes("enter");
    assert!(view.read_with(cx, |v, _| v.add_panel.is_none()));
    assert!(rows(&view, cx).contains(&f14));

    // Rows outlive a change of profile.
    view.update(cx, |view, cx| {
        view.edit(cx, |e| e.select_profile(1));
        view.reset_widgets();
    });
    assert!(rows(&view, cx).contains(&f14));

    cx.update(|window, cx| view.update(cx, |view, cx| view.open_add_button(window, cx)));
    draw(cx);
    cx.simulate_keystrokes("escape");
    assert!(view.read_with(cx, |v, _| v.add_panel.is_none()));
}

#[gpui::test]
fn an_identified_button_gets_a_row(cx: &mut TestAppContext) {
    let (view, cx) = open(cx);
    view.update(cx, |view, cx| {
        view.edit(cx, |e| e.set_action(Button::Back, None));
    });
    cx.update(|window, cx| view.update(cx, |view, cx| view.identify(window, cx)));
    cx.executor().advance_clock(Duration::from_secs(2));
    cx.run_until_parked();
    view.read_with(cx, |v, _| {
        assert!(v.added.contains(&Button::Back));
        assert_eq!(v.identified, Some(Button::Back));
    });
}

#[gpui::test]
fn an_identified_row_fades_out(cx: &mut TestAppContext) {
    let (view, cx) = open(cx);
    let glow = |cx: &mut VisualTestContext| view.read_with(cx, |v, _| v.glow);
    let wait = |ms, cx: &mut VisualTestContext| {
        cx.executor().advance_clock(Duration::from_millis(ms));
        cx.run_until_parked();
    };
    view.update(cx, |view, cx| view.light_up(cx));
    wait(2900, cx);
    assert_eq!(glow(cx), 1.);
    // Another press starts over.
    view.update(cx, |view, cx| view.light_up(cx));
    wait(2900, cx);
    assert_eq!(glow(cx), 1.);
    let mut last = 1.;
    let mut dimmer = 0;
    for _ in 0..40 {
        wait(40, cx);
        let now = glow(cx);
        assert!(now <= last, "{now} after {last}");
        dimmer += u32::from(now < last);
        last = now;
    }
    assert!(dimmer > 10, "it went out in {dimmer} steps");
    assert_eq!(last, 0.);
}

#[gpui::test]
fn recording_a_macro(cx: &mut TestAppContext) {
    let (view, cx) = open(cx);
    record_macro(&view, cx);
    // Escape is a key like any other, and so is Tab.
    for key in ["ctrl-c", "escape", "tab"] {
        press(cx, key);
    }
    assert!(view.read_with(cx, |v, _| v.is_listening()));
    stop(&view, cx);
    // Nothing to ask about: the steps are in and the panel is gone.
    assert!(view.read_with(cx, |v, _| v.recorder.is_none() && v.can_apply()));
    let keys = |keys: &[Key]| SequenceStep::Keys {
        keys: keys.to_vec(),
    };
    let first = [
        keys(&[Key::Ctrl, Key::C]),
        keys(&[Key::Escape]),
        keys(&[Key::Tab]),
    ];
    assert_eq!(steps(&view, cx), first);

    // With steps already there, it asks.
    cx.update(|window, cx| view.update(cx, |view, cx| view.open_recorder(MACRO, window, cx)));
    draw(cx);
    press(cx, "a");
    stop(&view, cx);
    assert!(view.read_with(cx, |v, _| v.recorder.is_some()));
    assert_eq!(steps(&view, cx), first);
    cx.update(|window, cx| view.update(cx, |view, cx| view.use_recording(true, window, cx)));
    assert_eq!(steps(&view, cx).len(), 4);
}

#[gpui::test]
fn the_recorder_stops_without_focus_and_closes_the_held_key(cx: &mut TestAppContext) {
    let (view, cx) = open(cx);
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    record_macro(&view, cx);
    view.update(cx, |view, cx| {
        view.macro_key_down(&Keystroke::parse("a").unwrap(), false, false, cx)
    });
    cx.deactivate_window();
    cx.run_until_parked();
    assert!(!view.read_with(cx, |v, _| v.is_listening()));
    // The held key was released.
    assert_eq!(
        steps(&view, cx),
        [SequenceStep::Keys { keys: vec![Key::A] }]
    );
}

#[gpui::test]
fn recording_stops_after_a_minute(cx: &mut TestAppContext) {
    let (view, cx) = open(cx);
    record_macro(&view, cx);
    press(cx, "a");
    cx.executor().advance_clock(Duration::from_secs(61));
    cx.run_until_parked();
    assert!(!view.read_with(cx, |v, _| v.is_listening()));
    assert_eq!(steps(&view, cx).len(), 1);
}

#[gpui::test]
fn editing_a_long_macro(cx: &mut TestAppContext) {
    let (view, cx) = open(cx);
    view.update(cx, |view, cx| {
        view.edit(cx, |e| {
            if let Some(Action::Sequence { steps, .. }) = e.action_mut(MACRO) {
                *steps = vec![SequenceStep::Delay { ms: 10 }; 250];
            }
        });
        view.open_macro_editor(MACRO);
    });
    draw(cx);
    view.update(cx, |view, cx| {
        view.step_edit(MACRO, StepEdit::Insert(250), cx)
    });
    draw(cx);
    assert_eq!(steps(&view, cx).len(), 251);
    // Only what is in view is built.
    let built = view.read_with(cx, |v, _| {
        (0..251)
            .filter(|&i| v.widgets.has_dropdown(WidgetId::StepKind(MACRO, i)))
            .count()
    });
    assert!(built > 0 && built < 40, "{built} rows built");
    view.update(cx, |view, cx| {
        view.step_edit(MACRO, StepEdit::Remove(0), cx)
    });
    assert_eq!(steps(&view, cx).len(), 250);

    // An error names the step.
    view.update(cx, |view, cx| {
        view.edit(cx, |e| {
            if let Some(Action::Sequence { steps, .. }) = e.action_mut(MACRO) {
                steps[2] = SequenceStep::Keys { keys: Vec::new() };
            }
        });
    });
    draw(cx);
    view.read_with(cx, |v, _| {
        let invalid = v.invalid_here().expect("invalid");
        assert!(matches!(
            invalid.place,
            Place::Binding { step: Some(2), .. }
        ));
        assert!(!v.can_apply());
    });
}

#[gpui::test]
fn a_ready_made_shortcut_fills_the_action(cx: &mut TestAppContext) {
    let (view, cx) = open(cx);
    view.update(cx, |view, cx| {
        view.use_preset(Button::Back, Preset::Copy, cx)
    });
    draw(cx);
    view.read_with(cx, |v, _| {
        let action = v.editor.as_ref().unwrap().action(Button::Back);
        assert_eq!(action, Some(&Preset::Copy.action()));
        assert!(v.can_apply());
    });
}

#[gpui::test]
fn clicks_in_the_box_are_recorded(cx: &mut TestAppContext) {
    let (view, cx) = open(cx);
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    record_macro(&view, cx);
    let pad = cx.debug_bounds("click-pad").expect("click box").center();
    cx.simulate_click(pad, Default::default());
    cx.simulate_mouse_down(pad, MouseButton::Right, Default::default());
    cx.simulate_mouse_up(pad, MouseButton::Right, Default::default());
    draw(cx);
    assert!(view.read_with(cx, |v, _| v.is_listening()));
    press(cx, "a");
    stop(&view, cx);
    let click = |button| SequenceStep::Click { button };
    assert_eq!(
        steps(&view, cx),
        [
            click(Button::Left),
            click(Button::Right),
            SequenceStep::Keys { keys: vec![Key::A] },
        ]
    );
}

#[gpui::test]
fn picking_a_duplicate_key_adds_nothing(cx: &mut TestAppContext) {
    let (view, cx) = open(cx);
    let button = Button::Back;
    let target = KeyTarget { button, step: None };
    view.update(cx, |v, cx| {
        v.edit(cx, |e| {
            e.set_action(
                button,
                Some(Action::Keys {
                    keys: vec![Key::A, Key::B],
                    mode: KeyMode::Tap,
                }),
            )
        });
        v.add_chord_key(target, Key::A, cx);
    });
    view.read_with(cx, |v, _| {
        assert_eq!(
            v.editor.as_ref().unwrap().action(button),
            Some(&Action::Keys {
                keys: vec![Key::A, Key::B],
                mode: KeyMode::Tap,
            })
        );
    });
}

#[gpui::test]
fn a_full_chord_disables_the_picker_and_says_why(cx: &mut TestAppContext) {
    let (view, cx) = open(cx);
    let button = Button::Back;
    let target = KeyTarget { button, step: None };
    let keys = crate::model::ALL_KEYS[..16].to_vec();
    view.update(cx, |v, cx| {
        v.edit(cx, |e| {
            e.set_action(
                button,
                Some(Action::Keys {
                    keys: keys.clone(),
                    mode: KeyMode::Tap,
                }),
            )
        });
        v.add_chord_key(target, crate::model::ALL_KEYS[16], cx);
    });
    draw(cx);
    assert!(cx.debug_bounds("chord-full").is_some(), "no text says why");
    view.read_with(cx, |v, _| {
        assert_eq!(
            v.editor.as_ref().unwrap().action(button),
            Some(&Action::Keys {
                keys: keys.clone(),
                mode: KeyMode::Tap,
            })
        );
    });
}

fn macro_with_steps(view: &Entity<SettingsView>, cx: &mut VisualTestContext, n: usize) {
    view.update(cx, |view, cx| {
        view.edit(cx, |e| {
            e.set_action(
                MACRO,
                Some(Action::Sequence {
                    steps: vec![SequenceStep::Delay { ms: 1 }; n],
                    playback: Playback::Once,
                    times: 1,
                    gap_ms: 0,
                }),
            )
        });
        view.widgets.forget_parameters(MACRO);
        view.open_macro_editor(MACRO);
    });
    draw(cx);
}

#[gpui::test]
fn edit_macro_button_stays_visible_at_900_in_spanish(cx: &mut TestAppContext) {
    let (view, cx) = open_lang(cx, Lang::Es);
    view.update(cx, |view, _| view.open_macro_editor(MACRO));
    cx.simulate_resize(gpui::size(gpui::px(900.), gpui::px(560.)));
    draw(cx);
    let bounds = cx.debug_bounds("edit-macro").expect("edit macro button");
    assert!(bounds.left() >= gpui::px(0.), "{bounds:?}");
    assert!(bounds.right() <= gpui::px(900.), "{bounds:?}");
    assert!(bounds.size.width > gpui::px(0.), "{bounds:?}");
}

#[gpui::test]
fn recorder_panel_fits_at_900x560_in_spanish(cx: &mut TestAppContext) {
    let (view, cx) = open_lang(cx, Lang::Es);
    cx.simulate_resize(gpui::size(gpui::px(900.), gpui::px(560.)));
    draw(cx);
    cx.update(|window, cx| view.update(cx, |view, cx| view.open_recorder(MACRO, window, cx)));
    draw(cx);
    let bounds = cx.debug_bounds("recorder-panel").expect("recorder panel");
    assert!(bounds.left() >= gpui::px(0.), "{bounds:?}");
    assert!(bounds.top() >= gpui::px(0.), "{bounds:?}");
    assert!(bounds.right() <= gpui::px(900.), "{bounds:?}");
    assert!(bounds.bottom() <= gpui::px(560.), "{bounds:?}");
}

#[gpui::test]
fn append_overflow_is_reported(cx: &mut TestAppContext) {
    let (view, cx) = open(cx);
    macro_with_steps(&view, cx, 510);
    view.update(cx, |v, _| v.record_timing = false);
    cx.update(|window, cx| view.update(cx, |view, cx| view.open_recorder(MACRO, window, cx)));
    draw(cx);
    for k in ["a", "b", "c", "d", "e"] {
        press(cx, k);
    }
    stop(&view, cx);
    cx.update(|window, cx| view.update(cx, |view, cx| view.use_recording(true, window, cx)));
    let n = steps(&view, cx).len();
    let (msg, notice) = view.read_with(cx, |v, _| (v.message.is_some(), v.notice.clone()));
    assert!(
        msg || notice.is_some(),
        "{n} steps, 3 recorded keys dropped without a word"
    );
}

#[gpui::test]
fn closing_the_editor_forgets_invalid_numbers(cx: &mut TestAppContext) {
    let (view, cx) = open(cx);
    macro_with_steps(&view, cx, 3);
    let id = WidgetId::StepDelay(MACRO, 1);
    let input = cx.update(|window, cx| {
        view.update(cx, |view, cx| {
            view.input(id, "", "", window, cx, |_, _, _| {})
        })
    });
    cx.update(|window, cx| input.focus_handle(cx).focus(window, cx));
    cx.simulate_input("x");
    view.read_with(cx, |v, _| assert!(v.widgets.invalid.contains(&id)));
    view.update(cx, |v, cx| v.toggle_macro(MACRO, cx));
    draw(cx);
    view.read_with(cx, |v, _| {
        assert!(v.open_macro.is_none());
        assert!(v.invalid_here().is_none(), "nothing marks the row");
        assert!(
            v.can_apply(),
            "Apply blocked by a field that is not on screen"
        );
    });
}

#[gpui::test]
fn config_pushed_while_recording_keeps_it(cx: &mut TestAppContext) {
    let (view, cx) = open(cx);
    view.update(cx, |v, _| v.record_timing = false);
    cx.update(|window, cx| view.update(cx, |view, cx| view.open_recorder(MACRO, window, cx)));
    draw(cx);
    press(cx, "a");
    let mut other = view.read_with(cx, |v, _| v.editor.as_ref().unwrap().draft.clone());
    other.profiles[0].layers[0].name = "pushed".into();
    view.update(cx, |v, _| lock(&v.session).backend().save(&other).unwrap());
    cx.update(|window, cx| view.update(cx, |v, cx| v.refresh(window, cx)));
    cx.run_until_parked();
    draw(cx);
    let focused = cx.update(|window, cx| window.focused(cx).is_some());
    view.read_with(cx, |v, _| {
        assert!(
            v.recorder.is_some(),
            "recording thrown away; message={} notice={:?} focused={focused}",
            v.message.is_some(),
            v.notice
        );
        assert!(v.pending_snapshot.is_some());
    });
    stop(&view, cx);
    cx.update(|window, cx| view.update(cx, |view, cx| view.use_recording(false, window, cx)));
    draw(cx);
    view.read_with(cx, |v, _| {
        assert!(v.recorder.is_none() && v.pending_snapshot.is_none());
        assert_eq!(
            v.steps(MACRO).unwrap(),
            [SequenceStep::Keys { keys: vec![Key::A] }]
        );
        assert!(v.conflict);
        assert_eq!(
            v.editor.as_ref().unwrap().saved().profiles[0].layers[0].name,
            "pushed"
        );
    });
}

#[gpui::test]
fn chord_picker_is_visible_at_900_in_spanish_with_six_keys(cx: &mut TestAppContext) {
    let (view, cx) = open_lang(cx, Lang::Es);
    view.update(cx, |view, cx| {
        view.edit(cx, |e| {
            let layer = &mut e.draft.profiles[0].layers[0];
            layer.bindings.clear();
            layer.bindings.insert(
                MACRO,
                Action::Sequence {
                    steps: vec![SequenceStep::Keys {
                        keys: vec![
                            Key::Ctrl,
                            Key::Shift,
                            Key::Alt,
                            Key::Super,
                            Key::PageDown,
                            Key::F12,
                        ],
                    }],
                    playback: Playback::Once,
                    times: 1,
                    gap_ms: 0,
                },
            );
        });
        view.reset_widgets();
        view.open_macro_editor(MACRO);
    });
    cx.simulate_resize(gpui::size(gpui::px(900.), gpui::px(560.)));
    draw(cx);
    let bounds = cx.debug_bounds("add-key").expect("key picker");
    let row = cx.debug_bounds("step-row").expect("step row");
    assert!(bounds.left() >= gpui::px(0.), "{bounds:?}");
    assert!(bounds.right() <= gpui::px(900.), "{bounds:?}");
    assert!(bounds.bottom() <= gpui::px(560.), "{bounds:?}");
    assert!(bounds.size.width > gpui::px(0.), "{bounds:?}");
    assert!(
        bounds.top() >= row.top() && bounds.bottom() <= row.bottom(),
        "{bounds:?} outside {row:?}"
    );
}

#[gpui::test]
fn closing_the_add_panel_mid_capture_ignores_the_result(cx: &mut TestAppContext) {
    let (view, cx) = open(cx);
    cx.update(|window, cx| view.update(cx, |view, cx| view.open_add_button(window, cx)));
    draw(cx);
    cx.update(|window, cx| {
        view.update(cx, |view, cx| {
            view.identify(window, cx);
            view.close_add_button(window, cx);
            assert!(view.capturing, "still armed");
            assert!(view.added.is_empty());
        })
    });
    cx.run_until_parked();
    view.read_with(cx, |v, _| {
        assert!(v.added.is_empty(), "cancelled, yet added {:?}", v.added)
    });
}

#[gpui::test]
fn escape_closes_the_add_panel_and_cancels_capture(cx: &mut TestAppContext) {
    let (view, cx) = open(cx);
    cx.update(|window, cx| view.update(cx, |view, cx| view.open_add_button(window, cx)));
    draw(cx);
    cx.update(|window, cx| view.update(cx, |view, cx| view.identify(window, cx)));
    cx.simulate_keystrokes("escape");
    view.read_with(cx, |v, _| assert!(v.add_panel.is_none()));
    cx.run_until_parked();
    view.read_with(cx, |v, _| {
        assert!(v.added.is_empty(), "cancelled, yet added {:?}", v.added)
    });
}

#[gpui::test]
fn choosing_from_the_add_list_cancels_capture(cx: &mut TestAppContext) {
    let (view, cx) = open(cx);
    let chosen = Button::Key(Key::F14);
    cx.update(|window, cx| view.update(cx, |view, cx| view.open_add_button(window, cx)));
    draw(cx);
    cx.update(|window, cx| {
        view.update(cx, |view, cx| {
            view.identify(window, cx);
            view.add_button(chosen, window, cx);
        })
    });
    cx.run_until_parked();
    view.read_with(cx, |v, _| {
        assert_eq!(v.added, std::collections::BTreeSet::from([chosen]));
    });
}

#[gpui::test]
fn unsetting_a_bound_button_keeps_its_row(cx: &mut TestAppContext) {
    let (view, cx) = open(cx);
    let b = Button::Extra3;
    let before = rows(&view, cx).contains(&b);
    view.update(cx, |v, cx| {
        v.edit(cx, |e| e.set_action_kind(b, ActionKind::Unset))
    });
    assert!(
        before && rows(&view, cx).contains(&b),
        "row vanished while editing it"
    );
}

#[gpui::test]
fn step_delay_over_sixty_seconds_is_marked_in_place(cx: &mut TestAppContext) {
    let (view, cx) = open(cx);
    view.update(cx, |view, cx| {
        view.edit(cx, |e| {
            e.set_action(
                MACRO,
                Some(Action::Sequence {
                    steps: vec![SequenceStep::Delay { ms: 0 }, SequenceStep::Delay { ms: 1 }],
                    playback: Playback::Once,
                    times: 1,
                    gap_ms: 0,
                }),
            )
        });
        view.widgets.forget_parameters(MACRO);
        view.open_macro_editor(MACRO);
    });
    draw(cx);
    let id = WidgetId::StepDelay(MACRO, 1);
    let input = cx.update(|window, cx| {
        view.update(cx, |view, cx| {
            view.input(id, "", "", window, cx, |_, _, _| {})
        })
    });
    for (text, marked) in [
        ("", true),
        ("0", false),
        ("-5", true),
        ("99999999999", true),
        ("60001", true),
        ("60000", false),
    ] {
        cx.update(|window, cx| input.focus_handle(cx).focus(window, cx));
        cx.simulate_keystrokes("ctrl-a backspace");
        if !text.is_empty() {
            cx.simulate_input(text);
        }
        view.read_with(cx, |v, _| {
            assert_eq!(
                v.widgets.invalid.contains(&id),
                marked,
                "{text} marked={:?} step={:?}",
                v.widgets.invalid.contains(&id),
                v.steps(MACRO).unwrap()[1]
            );
            assert!(v.invalid_here().is_none(), "{text} marked in the draft");
        });
    }
}

#[gpui::test]
fn empty_macro_elsewhere_does_not_block_apply(cx: &mut TestAppContext) {
    let mut config = Config::default();
    let mut other = config.profiles[0].clone();
    other.name = "Other".into();
    other.matches = vec![mousecraft_core::config::AppMatch {
        class: Some("x".into()),
        ..Default::default()
    }];
    other.layers[0].bindings.insert(
        MACRO,
        Action::Sequence {
            steps: vec![],
            playback: Playback::Once,
            times: 1,
            gap_ms: 0,
        },
    );
    config.profiles.push(other);
    let editor = crate::model::Editor::new(config);
    assert!(editor.invalid().is_none());
    assert!(editor.empty_macro_warning().is_some());
    let _ = cx;
}

#[gpui::test]
fn once_round_trip_keeps_the_pause(cx: &mut TestAppContext) {
    use crate::model::RunMode;
    let mut a = Action::Sequence {
        steps: vec![SequenceStep::Delay { ms: 1 }],
        playback: Playback::Toggle,
        times: 1,
        gap_ms: 50,
    };
    RunMode::Once.apply(&mut a);
    RunMode::Toggle.apply(&mut a);
    assert!(matches!(a, Action::Sequence { gap_ms: 50, .. }), "{a:?}");
    let _ = cx;
}

#[gpui::test]
fn opening_the_add_panel_clears_an_old_error(cx: &mut TestAppContext) {
    let (view, cx) = open(cx);
    cx.update(|window, cx| {
        view.update(cx, |view, cx| {
            view.fail("unrelated".into());
            view.open_add_button(window, cx);
            assert!(view.message.is_none(), "panel shows an unrelated old error");
        })
    });
}

#[gpui::test]
fn moving_a_step_with_its_button_keeps_focus_on_the_moved_step(cx: &mut TestAppContext) {
    let (view, cx) = open(cx);
    view.update(cx, |view, cx| {
        view.edit(cx, |e| {
            if let Some(Action::Sequence { steps, .. }) = e.action_mut(MACRO) {
                *steps = [1, 2, 3].map(|ms| SequenceStep::Delay { ms }).to_vec();
            }
        });
        view.widgets.forget_parameters(MACRO);
        view.open_macro_editor(MACRO);
    });
    draw(cx);
    view.update(cx, |view, cx| view.step_edit(MACRO, StepEdit::Down(0), cx));
    draw(cx);
    cx.simulate_keystrokes("enter");
    cx.simulate_event(gpui::KeyUpEvent {
        keystroke: Keystroke::parse("enter").expect("keystroke"),
    });
    draw(cx);
    let delays = |cx: &mut VisualTestContext| -> Vec<u32> {
        view.read_with(cx, |v, _| {
            v.steps(MACRO)
                .unwrap()
                .iter()
                .map(|step| match step {
                    SequenceStep::Delay { ms } => *ms,
                    _ => 0,
                })
                .collect()
        })
    };
    assert_eq!(delays(cx), [2, 3, 1]);
}

#[gpui::test]
fn keys_held_at_the_sixty_second_limit_are_released_first(cx: &mut TestAppContext) {
    let (view, cx) = open(cx);
    record_macro(&view, cx);
    view.update(cx, |view, cx| {
        view.macro_key_down(&Keystroke::parse("w").unwrap(), false, false, cx);
        view.macro_key_down(&Keystroke::parse("a").unwrap(), false, false, cx);
    });
    cx.executor().advance_clock(Duration::from_secs(61));
    cx.run_until_parked();
    assert!(!view.read_with(cx, |v, _| v.is_listening()));
    assert_eq!(
        steps(&view, cx),
        [
            SequenceStep::KeyDown { key: Key::W },
            SequenceStep::Keys { keys: vec![Key::A] },
            SequenceStep::KeyUp { key: Key::W }
        ]
    );
}

#[gpui::test]
fn enye_while_holding_w_does_not_release_w(cx: &mut TestAppContext) {
    let (view, cx) = open(cx);
    view.update(cx, |v, _| v.record_timing = false);
    record_macro(&view, cx);
    let ks = |key: &str, c: &str| gpui::Keystroke {
        key: key.into(),
        key_char: Some(c.into()),
        ..Default::default()
    };
    let (w, n, a) = (ks("w", "w"), ks(";", "ñ"), ks("a", "a"));
    let down = |k: &gpui::Keystroke| gpui::KeyDownEvent {
        keystroke: k.clone(),
        is_held: false,
        prefer_character_input: false,
    };
    let up = |k: &gpui::Keystroke| gpui::KeyUpEvent {
        keystroke: k.clone(),
    };
    cx.simulate_event(down(&w));
    cx.simulate_event(down(&n));
    cx.simulate_event(up(&n));
    cx.simulate_event(down(&a));
    cx.simulate_event(up(&a));
    cx.simulate_event(up(&w));
    stop(&view, cx);
    view.read_with(cx, |v, _| {
        let Some(super::macro_editor::RecorderState::Done(done)) =
            v.recorder.as_ref().map(|r| &r.state)
        else {
            panic!("not done")
        };
        assert_eq!(
            done.steps,
            [
                SequenceStep::KeyDown { key: Key::W },
                SequenceStep::Keys { keys: vec![Key::A] },
                SequenceStep::KeyUp { key: Key::W }
            ],
            "unmapped {:?}",
            done.unmapped
        );
    });
}

fn forty_numbered_steps(view: &Entity<SettingsView>, cx: &mut VisualTestContext) {
    view.update(cx, |view, cx| {
        view.edit(cx, |e| {
            if let Some(Action::Sequence { steps, .. }) = e.action_mut(MACRO) {
                *steps = (1..=40).map(|ms| SequenceStep::Delay { ms }).collect();
            }
        });
        view.widgets.forget_parameters(MACRO);
        view.open_macro_editor(MACRO);
    });
    draw(cx);
}

#[gpui::test]
fn moving_a_step_past_the_visible_rows_keeps_going(cx: &mut TestAppContext) {
    let (view, cx) = open(cx);
    forty_numbered_steps(&view, cx);
    let at = |view: &Entity<SettingsView>, cx: &mut VisualTestContext| {
        let moved = SequenceStep::Delay { ms: 1 };
        steps(view, cx).iter().position(|s| *s == moved).unwrap()
    };
    for (edit, range) in [
        (StepEdit::Down(0), (1..39).collect::<Vec<_>>()),
        (StepEdit::Up(38), (0..38).rev().collect()),
    ] {
        view.update(cx, |view, cx| view.step_edit(MACRO, edit, cx));
        draw(cx);
        for expected in range {
            assert_eq!(at(&view, cx), expected);
            assert!(view.read_with(cx, |v, _| v.step_focus.is_none()));
            if (1..38).contains(&expected) {
                press(cx, "enter");
                draw(cx);
            }
        }
    }
}

#[gpui::test]
fn deleting_a_profile_adds_no_rows(cx: &mut TestAppContext) {
    let (view, cx) = open(cx);
    view.update(cx, |view, cx| {
        view.edit(cx, |e| e.select_profile(1));
        view.edit(cx, |e| {
            e.set_action(Button::Key(Key::F20), Some(Action::Disabled));
        });
        view.edit(cx, |e| e.delete_profile());
        assert!(view.added.is_empty(), "{:?}", view.added);
    });
}

#[gpui::test]
fn the_empty_macro_warning_does_not_hide_the_state(cx: &mut TestAppContext) {
    let (view, cx) = open(cx);
    view.update(cx, |view, cx| {
        view.edit(cx, |e| {
            if let Some(Action::Sequence { steps, .. }) = e.action_mut(MACRO) {
                steps.clear();
            }
            // In the selected profile it is an error, elsewhere a warning.
            e.select_profile(1);
        });
        let (text, _) = view.footer_note(cx);
        let empty = Lang::En.empty_macro();
        assert!(text.starts_with(Lang::En.unsaved()), "{text}");
        assert!(text.ends_with(empty), "{text}");
    });
    cx.update(|window, cx| view.update(cx, |view, cx| view.apply(window, cx)));
    cx.run_until_parked();
    view.update(cx, |view, cx| {
        let saved = view.message.as_ref().expect("a result").text.clone();
        let (text, _) = view.footer_note(cx);
        assert!(text.starts_with(saved.trim_end_matches('.')), "{text}");
        assert!(text.ends_with(Lang::En.empty_macro()), "{text}");
    });
}

#[gpui::test]
fn a_chord_of_any_size_fits_its_step_row(cx: &mut TestAppContext) {
    let (view, cx) = open(cx);
    // The longest names first.
    let mut longest = crate::model::ALL_KEYS.to_vec();
    longest.sort_by_key(|&key| std::cmp::Reverse(Lang::Es.key(key).chars().count()));
    let shortest: Vec<Key> = longest.iter().rev().copied().collect();
    let target = KeyTarget {
        button: MACRO,
        step: Some(0),
    };
    for lang in [Lang::En, Lang::Es] {
        for keys in [&longest, &shortest] {
            for count in [0, 1, 3, 4, 9, 10, 15, 16] {
                view.update(cx, |view, cx| {
                    view.lang = lang;
                    view.edit(cx, |e| {
                        if let Some(Action::Sequence { steps, .. }) = e.action_mut(MACRO) {
                            *steps = vec![SequenceStep::Keys {
                                keys: keys[..count].to_vec(),
                            }];
                        }
                    });
                    view.reset_widgets();
                    view.open_macro_editor(MACRO);
                });
                for width in [900., 1180., 1600.] {
                    cx.simulate_resize(gpui::size(gpui::px(width), gpui::px(900.)));
                    for (recording, unrecordable) in [(false, false), (true, false), (true, true)] {
                        view.update(cx, |view, _| {
                            view.recording = recording.then_some(target);
                            view.unrecordable = unrecordable;
                        });
                        draw(cx);
                        let row = cx.debug_bounds("step-row").expect("step row");
                        let editor = cx.debug_bounds("step-keys").expect("keys");
                        assert!(
                            editor.bottom() <= row.bottom(),
                            "{count} keys at {width}, {lang:?}, recording {recording}: \
                             {editor:?} outside {row:?}"
                        );
                    }
                }
            }
        }
    }
}

#[gpui::test]
fn picking_a_language_changes_the_window_and_is_remembered(cx: &mut TestAppContext) {
    let dir = std::env::temp_dir().join(format!("mousecraft-ui-language-{}", std::process::id()));
    let path = dir.join("language");
    let (view, cx) = open(cx);
    view.update(cx, |view, _| {
        view.language_path = Some(path.clone());
        view.open_macro_editor(MACRO);
    });
    draw(cx);
    let action = |view: &Entity<SettingsView>, cx: &mut VisualTestContext| {
        let dropdown = cx.update(|window, cx| {
            view.update(cx, |view, cx| {
                let cached = WidgetId::Kind(Button::Left);
                assert!(view.widgets.has_dropdown(cached));
                view.dropdown(cached, Vec::new, None, window, cx, |_, _, _, _| {})
            })
        });
        dropdown.entity_id()
    };
    let before = action(&view, cx);
    let pick = |language, cx: &mut VisualTestContext| {
        cx.update(|window, cx| view.update(cx, |view, cx| view.set_language(language, window, cx)));
        draw(cx);
    };

    pick(Some(Lang::Es), cx);
    assert_eq!(cx.window_title().as_deref(), Some("Ajustes de mousecraft"));
    assert_ne!(
        action(&view, cx),
        before,
        "the dropdowns are made again with their new texts"
    );
    assert_eq!(crate::language::load(&path), Some(Lang::Es));
    view.read_with(cx, |view, _| {
        assert_eq!((view.lang, view.language), (Lang::Es, Some(Lang::Es)));
        assert_eq!(view.open_macro, Some(MACRO), "the open editor stays open");
    });

    pick(None, cx);
    assert!(!path.exists());
    view.read_with(cx, |view, _| {
        assert_eq!((view.lang, view.language), (Lang::from_env(), None));
    });

    // A folder that cannot be written: the language changes and the user is told.
    std::fs::create_dir_all(&path).unwrap();
    pick(Some(Lang::Es), cx);
    view.read_with(cx, |view, _| {
        assert_eq!(view.lang, Lang::Es);
        assert!(view.message.as_ref().is_some_and(|message| message.error));
    });
    std::fs::remove_dir_all(&dir).unwrap();
}

#[gpui::test]
fn a_language_change_keeps_an_invalid_number(cx: &mut TestAppContext) {
    let (view, cx) = open(cx);
    draw(cx);
    let id = WidgetId::ScrollNumber(Button::Back, ScrollField::Speed);
    let input = cx.update(|window, cx| {
        view.update(cx, |view, cx| {
            view.input(id, "", "", window, cx, |_, _, _| {})
        })
    });
    cx.update(|window, cx| input.focus_handle(cx).focus(window, cx));
    cx.simulate_input("x");
    view.read_with(cx, |v, _| assert!(v.widgets.invalid.contains(&id)));
    cx.update(|window, cx| {
        view.update(cx, |view, cx| view.set_language(Some(Lang::Es), window, cx))
    });
    draw(cx);
    view.read_with(cx, |v, _| {
        assert!(v.widgets.invalid.contains(&id) && !v.can_apply());
    });
    let shown = cx.update(|window, cx| {
        view.update(cx, |view, cx| {
            view.input(id, "", "", window, cx, |_, _, _| {})
        })
        .read(cx)
        .value()
    });
    assert!(shown.contains('x'), "{shown}");
}

#[gpui::test]
fn the_language_menu_fits_at_900(cx: &mut TestAppContext) {
    let (view, cx) = open(cx);
    cx.simulate_resize(gpui::size(gpui::px(900.), gpui::px(560.)));
    for kind in [BackendKind::Ipc, BackendKind::File] {
        for lang in Lang::ALL {
            view.update(cx, |view, cx| {
                view.lang = lang;
                view.kind = Some(kind);
                view.starting = true;
                view.pause_pending = Some(true);
                view.overdue = usize::from(kind == BackendKind::Ipc);
                let app = view.status.as_mut().and_then(|s| s.active_app.as_mut());
                app.expect("app").process_name = "a-program-with-a-very-long-name".repeat(3);
                cx.notify();
            });
            draw(cx);
            let bounds = cx.debug_bounds("language").expect("language menu");
            assert!(
                bounds.left() >= gpui::px(0.) && bounds.right() <= gpui::px(900.),
                "{kind:?} {lang:?}: {bounds:?}"
            );
        }
    }
}

#[gpui::test]
fn the_language_menu_works_with_mouse_and_keyboard(cx: &mut TestAppContext) {
    let (view, cx) = open(cx);
    draw(cx);
    let pick = |downs: usize, cx: &mut VisualTestContext| {
        let button = cx.debug_bounds("language").expect("language menu");
        cx.simulate_click(button.center(), gpui::Modifiers::none());
        draw(cx);
        for _ in 0..downs {
            cx.simulate_keystrokes("down");
        }
        cx.simulate_keystrokes("enter");
        draw(cx);
    };
    // The system's language, English, Spanish.
    pick(3, cx);
    view.read_with(cx, |view, _| assert_eq!(view.language, Some(Lang::Es)));
    pick(2, cx);
    view.read_with(cx, |view, _| assert_eq!(view.language, Some(Lang::En)));
    pick(1, cx);
    view.read_with(cx, |view, _| assert_eq!(view.language, None));
}
