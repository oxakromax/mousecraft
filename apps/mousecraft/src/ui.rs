//! The window: its state, and how backend results flow into it.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui::{AppContext, Context, FocusHandle, Keystroke, Subscription, Window};
use mousecraft_core::config::{Action, AppMatch, SequenceStep};
use mousecraft_core::{AppInfo, Button, Key};
use mousecraft_ipc::Status;

use crate::Options;
use crate::backend::{
    Backend, BackendError, BackendKind, Result, Session, Snapshot, connect_for_capture, guard, lock,
};
use crate::model::{Editor, recorded_key};
use crate::strings::Lang;

mod view;
mod widgets;

use widgets::{NewProfileForm, Widgets};

const POLL: Duration = Duration::from_secs(2);
const CAPTURE_MS: u32 = 5000;
/// A call still unanswered after this shows "daemon not responding".
const SLOW: Duration = Duration::from_secs(2);

/// Where a recorded or picked key goes: a binding, or one of its sequence steps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct KeyTarget {
    pub button: Button,
    pub step: Option<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CallState {
    Waiting,
    Overdue,
    Done,
}

/// Follows one backend call, to notice when it takes too long.
struct Watch(Rc<Cell<CallState>>);

pub struct Message {
    pub text: String,
    pub error: bool,
}

pub struct SettingsView {
    lang: Lang,
    /// Only locked from background tasks.
    session: Arc<Mutex<Session>>,
    kind: Option<BackendKind>,
    status: Option<Status>,
    editor: Option<Editor>,
    load_error: Option<BackendError>,
    conflict: bool,
    applying: bool,
    message: Option<Message>,
    /// Something the last edit changed beyond what was asked.
    notice: Option<String>,
    /// Calls past their deadline.
    overdue: usize,
    /// The Pause state asked for and not yet confirmed.
    pause_pending: Option<bool>,
    /// Waiting for the user to confirm removing a layer.
    confirm_remove_layer: bool,
    /// Bumped around every write, so refreshes that raced with it are dropped.
    epoch: u64,
    widgets: Widgets,
    new_profile: Option<NewProfileForm>,
    capturing: bool,
    identified: Option<Button>,
    recording: Option<KeyTarget>,
    /// What was being recorded when the mouse went down; the Record button uses
    /// it to toggle.
    recording_before_click: Option<KeyTarget>,
    /// The last key pressed while recording could not be recorded.
    unrecordable: bool,
    focus: FocusHandle,
    /// `--show`, applied once the config is there.
    show: Option<String>,
    _keystrokes: Subscription,
    _activation: Subscription,
}

impl SettingsView {
    pub fn new(options: &Options, lang: Lang, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let session = if options.demo {
            Session::demo()
        } else {
            Session::auto()
        };

        // Interception runs before key bindings, so Tab, Enter and friends can
        // be recorded as part of a chord.
        let weak = cx.entity().downgrade();
        let handle = window.window_handle();
        let keystrokes = cx.intercept_keystrokes(move |event, window, cx| {
            if window.window_handle() != handle {
                return;
            }
            let Some(view) = weak.upgrade() else { return };
            if view.read(cx).recording.is_none() {
                return;
            }
            cx.stop_propagation();
            // Keystrokes of symbols come without their Shift.
            let shift = event.keystroke.modifiers.shift || window.modifiers().shift;
            let spanish = is_spanish(cx.keyboard_layout().name());
            view.update(cx, |view, cx| {
                view.record(&event.keystroke, shift, spanish, cx)
            });
        });
        let activation = cx.observe_window_activation(window, |this, window, cx| {
            if !window.is_window_active() {
                this.stop_recording(cx);
            }
        });

        cx.spawn_in(window, async move |this, cx| {
            loop {
                let Ok(task) = this.update_in(cx, |this, window, cx| this.refresh(window, cx))
                else {
                    break;
                };
                task.await;
                cx.background_executor().timer(POLL).await;
            }
        })
        .detach();

        let focus = cx.focus_handle();
        focus.focus(window, cx);

        Self {
            lang,
            session: Arc::new(Mutex::new(session)),
            kind: None,
            status: None,
            editor: None,
            load_error: None,
            conflict: false,
            applying: false,
            message: None,
            notice: None,
            overdue: 0,
            pause_pending: None,
            confirm_remove_layer: false,
            epoch: 0,
            widgets: Widgets::default(),
            new_profile: None,
            capturing: false,
            identified: None,
            recording: None,
            recording_before_click: None,
            unrecordable: false,
            focus,
            show: options.demo.then(|| options.show.clone()).flatten(),
            _keystrokes: keystrokes,
            _activation: activation,
        }
    }

    fn watch(&self, deadline: Duration, window: &mut Window, cx: &mut Context<Self>) -> Watch {
        let state = Rc::new(Cell::new(CallState::Waiting));
        let watched = state.clone();
        cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(deadline).await;
            this.update(cx, |this, cx| {
                if watched.get() == CallState::Waiting {
                    watched.set(CallState::Overdue);
                    this.overdue += 1;
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
        Watch(state)
    }

    fn settle(&mut self, watch: Watch) {
        if watch.0.replace(CallState::Done) == CallState::Overdue {
            self.overdue -= 1;
        }
    }

    /// Run `call` on a background thread and hand its result to `done`. A panic
    /// in it arrives as an error.
    fn call<T: Send + 'static>(
        &self,
        deadline: Duration,
        window: &mut Window,
        cx: &mut Context<Self>,
        call: impl FnOnce(&Mutex<Session>) -> T + Send + 'static,
        done: impl FnOnce(&mut Self, Result<T>, &mut Window, &mut Context<Self>) + 'static,
    ) -> gpui::Task<()> {
        let session = self.session.clone();
        let task = cx.background_spawn(async move { guard(|| call(&session)) });
        let watch = self.watch(deadline, window, cx);
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            this.update_in(cx, |this, window, cx| {
                this.settle(watch);
                done(this, result, window, cx);
                cx.notify();
            })
            .ok();
        })
    }

    /// Like [`Self::call`] for one [`Backend`] method, reporting its error.
    fn request<T: Send + 'static>(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
        call: impl FnOnce(&mut dyn Backend) -> Result<T> + Send + 'static,
        done: impl FnOnce(&mut Self, Option<T>, &mut Window, &mut Context<Self>) + 'static,
    ) {
        self.call(
            SLOW,
            window,
            cx,
            move |session| call(lock(session).backend()),
            |this, result, window, cx| {
                let value = result
                    .and_then(|result| result)
                    .map_err(|e| this.fail_with(&e))
                    .ok();
                done(this, value, window, cx);
            },
        )
        .detach();
    }

    fn fail(&mut self, error: String) {
        self.message = Some(Message {
            text: error,
            error: true,
        });
    }

    fn fail_with(&mut self, error: &BackendError) {
        self.fail(self.lang.backend_error(error));
    }

    fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) -> gpui::Task<()> {
        let epoch = self.epoch;
        self.call(
            SLOW,
            window,
            cx,
            Session::refresh,
            move |this, snapshot, window, cx| match snapshot {
                Ok(snapshot) if this.epoch == epoch => this.apply_snapshot(snapshot, window, cx),
                Ok(_) => {}
                Err(error) => this.fail_with(&error),
            },
        )
    }

    fn apply_snapshot(&mut self, snapshot: Snapshot, window: &mut Window, cx: &mut Context<Self>) {
        self.kind = Some(snapshot.kind);
        self.status = snapshot.status;
        match snapshot.config {
            Ok(config) => {
                self.load_error = None;
                match &mut self.editor {
                    None => {
                        self.editor = Some(Editor::new(config));
                        if let Some(show) = self.show.take() {
                            self.show_view(&show, window, cx);
                        }
                    }
                    Some(editor) => {
                        let before = editor.draft.clone();
                        self.conflict |= editor.external_change(config);
                        if editor.draft != before {
                            self.reset_widgets();
                        }
                    }
                }
            }
            Err(error) => self.load_error = Some(error),
        }
        if self.editor.as_ref().is_some_and(|e| !e.is_dirty()) {
            self.conflict = false;
        }
    }

    /// `--show`: `add`, or `PROFILE:LAYER` as 0-based indices.
    fn show_view(&mut self, show: &str, window: &mut Window, cx: &mut Context<Self>) {
        if show == "add" {
            self.open_new_profile(window, cx);
            return;
        }
        let Some(editor) = &mut self.editor else {
            return;
        };
        let (profile, layer) = show.split_once(':').unwrap_or((show, "0"));
        editor.select_profile(profile.parse().unwrap_or(0));
        editor.select_layer(layer.parse().unwrap_or(0));
    }

    /// Change the draft. Clears the "Saved." note.
    pub fn edit(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut Editor)) {
        if let Some(editor) = &mut self.editor {
            change(editor);
            self.message = None;
            self.notice = None;
            self.confirm_remove_layer = false;
            cx.notify();
        }
    }

    /// Recreate every input widget from the draft on the next frame.
    pub fn reset_widgets(&mut self) {
        self.widgets = Widgets::default();
        self.recording = None;
        self.confirm_remove_layer = false;
    }

    fn can_apply(&self) -> bool {
        !self.applying
            && self.load_error.is_none()
            && self.widgets.invalid.is_empty()
            && self
                .editor
                .as_ref()
                .is_some_and(|e| e.is_dirty() && e.problems().is_empty())
    }

    fn apply(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_apply() {
            return;
        }
        let Some(editor) = &self.editor else { return };
        let config = editor.draft.clone();
        self.applying = true;
        self.message = None;
        self.epoch += 1;
        let sent = config.clone();
        self.request(
            window,
            cx,
            move |backend| backend.save(&sent),
            move |this, saved, _, _| {
                this.applying = false;
                this.epoch += 1;
                if saved.is_some() {
                    if let Some(editor) = &mut this.editor {
                        editor.mark_saved(config);
                    }
                    this.conflict = false;
                    this.message = Some(Message {
                        text: this.lang.applied().into(),
                        error: false,
                    });
                }
            },
        );
    }

    fn revert(&mut self, cx: &mut Context<Self>) {
        self.edit(cx, Editor::revert);
        self.conflict = false;
        self.reset_widgets();
    }

    /// The switch keeps showing the old state until the daemon confirms.
    fn set_paused(&mut self, paused: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.pause_pending.is_some() {
            return;
        }
        self.pause_pending = Some(paused);
        self.message = None;
        self.epoch += 1;
        self.request(
            window,
            cx,
            move |backend| backend.set_paused(paused),
            move |this, confirmed, _, _| {
                this.pause_pending = None;
                this.epoch += 1;
                if confirmed.is_some()
                    && let Some(status) = &mut this.status
                {
                    status.paused = paused;
                }
            },
        );
        cx.notify();
    }

    /// The Remove layer button. Removing a Default layer that others inherit
    /// asks first.
    fn remove_layer(&mut self, confirmed: bool, cx: &mut Context<Self>) {
        let Some(editor) = &self.editor else { return };
        if !confirmed && editor.removal_shifts_inherited() {
            self.confirm_remove_layer = true;
            cx.notify();
            return;
        }
        let mut disabled = Vec::new();
        self.edit(cx, |editor| disabled = editor.remove_layer());
        self.reset_widgets();
        if !disabled.is_empty() {
            self.notice = Some(self.lang.now_disabled(&disabled));
        }
    }

    fn start_daemon(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.message = None;
        self.request(
            window,
            cx,
            |backend| backend.start_daemon(),
            |_, _, _, _| {},
        );
    }

    fn identify(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(kind) = self.kind else { return };
        if self.capturing {
            return;
        }
        self.capturing = true;
        self.identified = None;
        self.message = None;
        self.call(
            Duration::from_millis(CAPTURE_MS.into()) + SLOW,
            window,
            cx,
            move |_| connect_for_capture(kind)?.capture_button(CAPTURE_MS),
            |this, result, _, _| {
                this.capturing = false;
                match result.and_then(|result| result) {
                    Ok(Some(button)) => this.identified = Some(button),
                    Ok(None) => this.fail(this.lang.identify_timeout().into()),
                    Err(error) => this.fail_with(&error),
                }
            },
        )
        .detach();
        cx.notify();
    }

    fn open_new_profile(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.stop_recording(cx);
        self.new_profile = Some(NewProfileForm::new(self.lang, window, cx));
        self.request(
            window,
            cx,
            |backend| backend.recent_apps(),
            |this, apps, _, _| {
                if let (Some(form), Some(apps)) = (&mut this.new_profile, apps) {
                    form.recent = apps;
                }
            },
        );
        cx.notify();
    }

    fn close_new_profile(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.new_profile = None;
        self.focus.focus(window, cx);
        cx.notify();
    }

    fn add_profile(
        &mut self,
        name: &str,
        entry: AppMatch,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut added = false;
        self.edit(cx, |editor| added = editor.add_profile(name, entry));
        if added {
            self.reset_widgets();
            self.close_new_profile(window, cx);
        }
    }

    fn add_recent_profile(&mut self, app: &AppInfo, window: &mut Window, cx: &mut Context<Self>) {
        let entry = AppMatch {
            process: Some(app.process_name.clone()),
            ..Default::default()
        };
        self.add_profile(&app.process_name, entry, window, cx);
    }

    /// The key list at `target`, if it still holds keys.
    fn keys(&mut self, target: KeyTarget) -> Option<&mut Vec<Key>> {
        match (
            self.editor.as_mut()?.action_mut(target.button)?,
            target.step,
        ) {
            (Action::Keys { keys, .. }, None) => Some(keys),
            (Action::Sequence { steps }, Some(step)) => match steps.get_mut(step)? {
                SequenceStep::Keys { keys } => Some(keys),
                _ => None,
            },
            _ => None,
        }
    }

    fn edit_keys(
        &mut self,
        target: KeyTarget,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut Vec<Key>),
    ) {
        if let Some(keys) = self.keys(target) {
            change(keys);
            self.message = None;
            cx.notify();
        }
    }

    fn start_recording(&mut self, target: KeyTarget, cx: &mut Context<Self>) {
        self.recording = Some(target);
        self.unrecordable = false;
        cx.notify();
    }

    fn stop_recording(&mut self, cx: &mut Context<Self>) {
        if self.recording.take().is_some() {
            cx.notify();
        }
    }

    /// The Record button: stops if it was recording when pressed.
    fn toggle_recording(&mut self, target: KeyTarget, cx: &mut Context<Self>) {
        if self.recording_before_click.take() == Some(target) {
            self.stop_recording(cx);
        } else {
            self.start_recording(target, cx);
        }
    }

    /// One keystroke while recording: Escape alone cancels, a key we can send
    /// replaces the chord, anything else says so.
    fn record(
        &mut self,
        keystroke: &Keystroke,
        shift: bool,
        spanish: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(target) = self.recording else { return };
        let modifiers = keystroke.modifiers;
        if keystroke.key == "escape" && !modifiers.modified() && !shift {
            self.stop_recording(cx);
            return;
        }
        let recorded = recorded_key(
            &keystroke.key,
            keystroke.key_char.as_deref(),
            shift,
            modifiers.control || modifiers.platform,
            spanish,
        );
        let Some((key, shift)) = recorded else {
            self.unrecordable = true;
            cx.notify();
            return;
        };
        let chord: Vec<Key> = [
            (modifiers.control, Key::Ctrl),
            (modifiers.alt, Key::Alt),
            (shift, Key::Shift),
            (modifiers.platform, Key::Super),
        ]
        .into_iter()
        .filter_map(|(held, key)| held.then_some(key))
        .chain([key])
        .collect();
        self.recording = None;
        self.edit_keys(target, cx, |keys| *keys = chord);
    }
}

/// Keyboard layout names as XKB and Windows give them.
fn is_spanish(layout: &str) -> bool {
    layout.contains("Spanish") || layout.contains("Latin American")
}

#[cfg(test)]
mod tests;
