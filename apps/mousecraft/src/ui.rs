//! The window: its state, and how backend results flow into it.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui::{AppContext, Context, FocusHandle, Keystroke, Subscription, Window};
use mousecraft_core::config::{Action, AppMatch, SequenceStep};
use mousecraft_core::{AppInfo, Button, Key};
use mousecraft_ipc::Status;

use crate::Options;
use crate::backend::{Backend, BackendKind, Result, Session, Snapshot};
use crate::model::{Editor, key_from_name};
use crate::strings::Lang;

mod view;
mod widgets;

use widgets::{NewProfileForm, Widgets};

const POLL: Duration = Duration::from_secs(2);
const CAPTURE_MS: u32 = 5000;

/// Where a recorded or picked key goes: a binding, or one of its sequence steps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct KeyTarget {
    pub button: Button,
    pub step: Option<usize>,
}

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
    load_error: Option<String>,
    conflict: bool,
    applying: bool,
    message: Option<Message>,
    /// Bumped around every write, so refreshes that raced with it are dropped.
    epoch: u64,
    widgets: Widgets,
    new_profile: Option<NewProfileForm>,
    capturing: bool,
    identified: Option<Button>,
    recording: Option<KeyTarget>,
    focus: FocusHandle,
    /// `--show`, applied once the config is there.
    show: Option<String>,
    _keystrokes: Subscription,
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
            view.update(cx, |view, cx| view.record(&event.keystroke, cx));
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
            epoch: 0,
            widgets: Widgets::default(),
            new_profile: None,
            capturing: false,
            identified: None,
            recording: None,
            focus,
            show: options.demo.then(|| options.show.clone()).flatten(),
            _keystrokes: keystrokes,
        }
    }

    /// Run `call` on a background thread and hand its result to `done`.
    fn call<T: Send + 'static>(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
        call: impl FnOnce(&mut Session) -> T + Send + 'static,
        done: impl FnOnce(&mut Self, T, &mut Window, &mut Context<Self>) + 'static,
    ) -> gpui::Task<()> {
        let session = self.session.clone();
        let task = cx.background_spawn(async move {
            call(
                &mut session
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()),
            )
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            this.update_in(cx, |this, window, cx| {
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
            window,
            cx,
            move |session| call(session.backend()),
            |this, result, window, cx| {
                let value = result.map_err(|e| this.fail(e)).ok();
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

    fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) -> gpui::Task<()> {
        let epoch = self.epoch;
        self.call(
            window,
            cx,
            Session::refresh,
            move |this, snapshot, window, cx| {
                if this.epoch == epoch {
                    this.apply_snapshot(snapshot, window, cx);
                }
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
            cx.notify();
        }
    }

    /// Recreate every input widget from the draft on the next frame.
    pub fn reset_widgets(&mut self) {
        self.widgets = Widgets::default();
        self.recording = None;
    }

    fn can_apply(&self) -> bool {
        !self.applying
            && self.load_error.is_none()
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

    fn set_paused(&mut self, paused: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.epoch += 1;
        if let Some(status) = &mut self.status {
            status.paused = paused;
        }
        self.request(
            window,
            cx,
            move |backend| backend.set_paused(paused),
            |this, _, _, _| this.epoch += 1,
        );
        cx.notify();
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
        if self.capturing {
            return;
        }
        self.capturing = true;
        self.identified = None;
        self.message = None;
        self.request(
            window,
            cx,
            |backend| backend.capture_button(CAPTURE_MS),
            |this, result, _, _| {
                this.capturing = false;
                match result {
                    Some(Some(button)) => this.identified = Some(button),
                    Some(None) => this.fail(this.lang.identify_timeout().into()),
                    None => {}
                }
            },
        );
        cx.notify();
    }

    fn open_new_profile(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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

    /// One keystroke while recording: Escape alone cancels, anything we know
    /// how to send replaces the chord.
    fn record(&mut self, keystroke: &Keystroke, cx: &mut Context<Self>) {
        let Some(target) = self.recording else { return };
        let modifiers = keystroke.modifiers;
        if keystroke.key == "escape" && !modifiers.modified() {
            self.recording = None;
            cx.notify();
            return;
        }
        let Some(key) = key_from_name(&keystroke.key) else {
            return;
        };
        let chord: Vec<Key> = [
            (modifiers.control, Key::Ctrl),
            (modifiers.alt, Key::Alt),
            (modifiers.shift, Key::Shift),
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

#[cfg(test)]
mod tests;
