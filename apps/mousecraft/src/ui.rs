//! The window: its state, and how backend results flow into it.

use std::cell::Cell;
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::StreamExt;
use futures::channel::mpsc;
use gpui::{AppContext, Context, FocusHandle, Keystroke, ScrollHandle, Subscription, Window};
use gpui_component::VirtualListScrollHandle;
use mousecraft_core::config::{Action, AppMatch, Config, SequenceStep, default_path};
use mousecraft_core::{Button, Key};
use mousecraft_ipc::Status;

use crate::Options;
use crate::backend::{
    Backend, BackendError, BackendKind, CaptureState, Link, Result, Risk, SaveRequest, Saved,
    Session, Snapshot, connect_for_capture, guard, lock, monitor,
};
use crate::language;
use crate::model::presets::Preset;
use crate::model::{Editor, left_still_clicks, recorded_key};
use crate::service;
use crate::strings::Lang;

mod add_button;
mod macro_editor;
mod view;
mod widgets;

use add_button::AddPanel;
use macro_editor::MacroRecorder;
use widgets::{NewProfileForm, Widgets};

const CAPTURE_MS: u32 = 5000;
/// A call still unanswered after this shows "daemon not responding".
const SLOW: Duration = Duration::from_secs(2);
/// How long an identified row stays lit before it fades.
const GLOW: Duration = Duration::from_secs(3);
const FADE: Duration = Duration::from_secs(1);
const FADE_STEPS: u32 = 25;
/// Starting the daemon waits for it to answer, so it may take longer.
const STARTING: Duration = Duration::from_secs(8);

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

/// The Left button of a Default layer stopped left-clicking, and the user has
/// not agreed to it yet.
pub struct LeftChange {
    /// 0-based.
    pub layer: usize,
    previous: Option<Action>,
}

pub struct Message {
    pub text: String,
    pub error: bool,
}

pub struct SettingsView {
    lang: Lang,
    /// The language the user picked; `None` follows the system.
    language: Option<Lang>,
    /// Where that choice is kept. `None` in the demo.
    language_path: Option<PathBuf>,
    /// Only locked from background tasks.
    session: Arc<Mutex<Session>>,
    kind: Option<BackendKind>,
    /// Whether the daemon monitor is subscribed.
    link_up: bool,
    refreshing: bool,
    /// Something changed while a refresh was running.
    refresh_again: bool,
    /// The last request to the daemon timed out.
    unresponsive: bool,
    /// Waiting for the user to confirm overwriting the config file.
    confirm_overwrite: Option<Risk>,
    /// The config file, checked and backed up before overwriting it. `None` in
    /// the demo.
    config_path: Option<PathBuf>,
    left_change: Option<LeftChange>,
    /// Waiting for a started daemon to answer.
    starting: bool,
    /// Makes [`monitor`] try to reach the daemon now.
    wake: Option<std::sync::mpsc::Sender<()>>,
    /// Whether the daemon starts at login; `None` hides the switch.
    autostart: Option<bool>,
    /// A failure to start the daemon or to change `autostart`.
    service_error: Option<String>,
    demo: bool,
    status: Option<Status>,
    editor: Option<Editor>,
    load_error: Option<BackendError>,
    /// The newest config snapshot that arrived while a recorder panel was open.
    pending_snapshot: Option<Snapshot>,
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
    capture_watch: Option<Arc<Mutex<CaptureState>>>,
    identified: Option<Button>,
    /// How strongly the row of `identified` is lit, from 1 to 0.
    glow: f32,
    /// Fades `glow`; replacing it stops the previous fade.
    _fade: gpui::Task<()>,
    recording: Option<KeyTarget>,
    /// What was being recorded when the mouse went down; the Record button uses
    /// it to toggle.
    recording_before_click: Option<KeyTarget>,
    /// The last key pressed while recording could not be recorded.
    unrecordable: bool,
    focus: FocusHandle,
    /// Rows the user asked for; they stay until the window closes.
    added: BTreeSet<Button>,
    table_scroll: ScrollHandle,
    add_panel: Option<AddPanel>,
    /// The row whose macro editor is open.
    open_macro: Option<Button>,
    step_scroll: VirtualListScrollHandle,
    /// A moved step's button to focus on the next frame.
    step_focus: Option<(Button, &'static str, usize)>,
    /// The row whose playback is "N times" even while the number is 1.
    counting: Option<Button>,
    recorder: Option<MacroRecorder>,
    record_timing: bool,
    /// Recorder panels opened so far.
    recordings: u64,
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
            let macro_recording = view.read(cx).is_listening();
            if view.read(cx).recording.is_none() && !macro_recording {
                return;
            }
            cx.stop_propagation();
            // Keystrokes of symbols come without their Shift.
            let shift = event.keystroke.modifiers.shift || window.modifiers().shift;
            let spanish = is_spanish(cx.keyboard_layout().name());
            view.update(cx, |view, cx| {
                if macro_recording {
                    view.macro_key_down(&event.keystroke, shift, spanish, cx)
                } else {
                    view.record(&event.keystroke, shift, spanish, cx)
                }
            });
        });
        let activation = cx.observe_window_activation(window, |this, window, cx| {
            if !window.is_window_active() {
                this.stop_recording(cx);
                this.finish_recording(window, cx);
            }
        });

        let mut wake = None;
        if !options.demo {
            let (sender, mut events) = mpsc::unbounded();
            wake = Some(monitor(sender));
            cx.spawn_in(window, async move |this, cx| {
                while let Some(link) = events.next().await {
                    let handled =
                        this.update_in(cx, |this, window, cx| this.on_link(link, window, cx));
                    if handled.is_err() {
                        break;
                    }
                }
            })
            .detach();
        }

        let focus = cx.focus_handle();
        focus.focus(window, cx);

        let mut view = Self {
            demo: options.demo,
            link_up: false,
            refreshing: false,
            refresh_again: false,
            unresponsive: false,
            confirm_overwrite: None,
            config_path: (!options.demo).then(default_path),
            left_change: None,
            starting: false,
            wake,
            // The demo never touches the system.
            autostart: options.demo.then_some(false),
            service_error: None,
            lang,
            language: options.language,
            language_path: (!options.demo).then(language::path),
            session: Arc::new(Mutex::new(session)),
            kind: None,
            status: None,
            editor: None,
            load_error: None,
            pending_snapshot: None,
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
            capture_watch: None,
            identified: None,
            glow: 0.,
            _fade: gpui::Task::ready(()),
            recording: None,
            recording_before_click: None,
            unrecordable: false,
            focus,
            added: BTreeSet::new(),
            table_scroll: ScrollHandle::new(),
            add_panel: None,
            open_macro: None,
            step_scroll: VirtualListScrollHandle::new(),
            step_focus: None,
            counting: None,
            recorder: None,
            record_timing: true,
            recordings: 0,
            show: options.show.clone(),
            _keystrokes: keystrokes,
            _activation: activation,
        };
        if options.demo {
            view.refresh(window, cx);
        } else {
            view.query_autostart(window, cx);
        }
        view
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
        self.unresponsive |= *error == BackendError::NotResponding;
        self.fail(self.lang.backend_error(error));
    }

    fn on_link(&mut self, link: Link, window: &mut Window, cx: &mut Context<Self>) {
        match link {
            Link::Up => self.link_up = true,
            Link::Down => {
                self.link_up = false;
                self.unresponsive = false;
            }
            Link::Changed => {}
        }
        self.refresh(window, cx);
    }

    /// Read the status and the config again. Calls made while one is running
    /// are folded into a single further one.
    fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.refreshing {
            self.refresh_again = true;
            return;
        }
        self.refreshing = true;
        let epoch = self.epoch;
        let up = self.link_up;
        self.call(
            SLOW,
            window,
            cx,
            move |session| {
                let mut session = lock(session);
                session.set_link(up);
                (session.backend().kind(), session.snapshot())
            },
            move |this, result, window, cx| {
                this.refreshing = false;
                match result {
                    // It raced with a write, so it may show the old state.
                    Ok((_, Ok(_))) if this.epoch != epoch => this.refresh_again = true,
                    Ok((_, Ok(snapshot))) => {
                        this.unresponsive = false;
                        this.apply_snapshot(snapshot, window, cx);
                    }
                    Ok((kind, Err(error))) => {
                        log::warn!("cannot read the daemon status: {error:?}");
                        this.kind = Some(kind);
                        this.unresponsive = error == BackendError::NotResponding;
                    }
                    Err(error) => this.fail_with(&error),
                }
                if std::mem::take(&mut this.refresh_again) {
                    this.refresh(window, cx);
                }
            },
        )
        .detach();
    }

    fn apply_snapshot(&mut self, snapshot: Snapshot, window: &mut Window, cx: &mut Context<Self>) {
        if self.recorder.is_some() {
            self.pending_snapshot = Some(snapshot);
            return;
        }
        self.pending_snapshot = None;
        let was_rejected = self.config_error().is_some();
        self.kind = Some(snapshot.kind);
        self.status = snapshot.status;
        if was_rejected && self.config_error().is_none() {
            self.confirm_overwrite = None;
        }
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
                            self.left_change = None;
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

    /// Apply the snapshot held back while a recorder panel was open.
    fn apply_pending_snapshot(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.recorder.is_none()
            && let Some(snapshot) = self.pending_snapshot.take()
        {
            self.apply_snapshot(snapshot, window, cx);
        }
    }

    /// `--show`: `PROFILE:LAYER` as 0-based indices, or one of the panels:
    /// `add`, `add-button`, and `macro` or `record` for the first macro.
    fn show_view(&mut self, show: &str, window: &mut Window, cx: &mut Context<Self>) {
        match show {
            "add" => return self.open_new_profile(window, cx),
            "add-button" => return self.open_add_button(window, cx),
            "macro" | "record" => {
                let first = self.editor.as_ref().and_then(|editor| {
                    let bindings = &editor.layer().bindings;
                    bindings
                        .iter()
                        .find(|(_, a)| matches!(a, Action::Sequence { .. }))
                        .map(|(&button, _)| button)
                });
                let Some(button) = first else { return };
                self.open_macro_editor(button);
                if show == "record" {
                    self.open_recorder(button, window, cx);
                }
                return;
            }
            _ => {}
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
        let mut unset = Vec::new();
        if let Some(editor) = &mut self.editor {
            let before = default_left(editor);
            let selected = editor.layer_index();
            let profile = editor.profile_index();
            let profiles = editor.draft.profiles.len();
            let bound: Vec<Button> = editor.layer().bindings.keys().copied().collect();
            change(editor);
            // Once a profile is deleted its index is another profile.
            if editor.profile_index() == profile
                && editor.layer_index() == selected
                && editor.draft.profiles.len() == profiles
            {
                unset.extend(
                    bound
                        .into_iter()
                        .filter(|&button| editor.action(button).is_none()),
                );
            }
            let after = default_left(editor);
            self.track_left(&before, &after, selected);
            self.message = None;
            self.notice = None;
            self.confirm_remove_layer = false;
            self.confirm_overwrite = None;
            cx.notify();
        }
        self.added.extend(unset);
    }

    /// Ask about a Left button of Default that an edit took the click from.
    /// `selected` is the layer that was selected, which is the removed one when
    /// there are fewer layers now.
    fn track_left(&mut self, before: &[Option<Action>], after: &[Option<Action>], selected: usize) {
        if after.len() < before.len()
            && let Some(change) = &mut self.left_change
            && change.layer > selected
        {
            change.layer -= 1;
        }
        if before.len() == after.len()
            && self.left_change.is_none()
            && let Some(layer) = (0..after.len()).find(|&i| {
                left_still_clicks(before[i].as_ref()) && !left_still_clicks(after[i].as_ref())
            })
        {
            self.left_change = Some(LeftChange {
                layer,
                previous: before[layer].clone(),
            });
        }
        if let Some(change) = &self.left_change
            && after
                .get(change.layer)
                .is_none_or(|action| left_still_clicks(action.as_ref()))
        {
            self.left_change = None;
        }
    }

    fn keep_left(&mut self, cx: &mut Context<Self>) {
        self.left_change = None;
        cx.notify();
    }

    fn undo_left(&mut self, cx: &mut Context<Self>) {
        let Some(change) = self.left_change.take() else {
            return;
        };
        self.edit(cx, |editor| {
            let Some(layer) = editor.draft.profiles[0].layers.get_mut(change.layer) else {
                return;
            };
            match change.previous {
                Some(action) => layer.bindings.insert(Button::Left, action),
                None => layer.bindings.remove(&Button::Left),
            };
        });
        self.reset_widgets();
    }

    /// Recreate every input widget from the draft on the next frame.
    pub fn reset_widgets(&mut self) {
        self.widgets = Widgets::default();
        self.recording = None;
        self.confirm_remove_layer = false;
        self.open_macro = None;
        self.step_focus = None;
        self.counting = None;
        self.recorder = None;
    }

    fn can_apply(&self) -> bool {
        !self.applying
            && self.left_change.is_none()
            && self.load_error.is_none()
            && self.widgets.invalid.is_empty()
            && self
                .editor
                .as_ref()
                .is_some_and(|e| e.is_dirty() && e.invalid().is_none())
    }

    /// Why the daemon is running on defaults instead of the config file.
    fn config_error(&self) -> Option<&str> {
        self.status.as_ref()?.config_error.as_deref()
    }

    /// The Apply button. Losing something in the config file asks first.
    fn apply(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.can_apply() {
            self.write(false, window, cx);
        }
    }

    fn overwrite(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.confirm_overwrite.is_some() && self.can_apply() {
            self.confirm_overwrite = None;
            self.write(true, window, cx);
        }
    }

    fn write(&mut self, confirmed: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = &self.editor else { return };
        let config = editor.draft.clone();
        let request = SaveRequest {
            config: config.clone(),
            known: editor.saved().clone(),
            file: self.config_path.clone(),
            daemon_rejects_file: self.config_error().is_some(),
            confirmed,
        };
        self.applying = true;
        self.message = None;
        self.epoch += 1;
        self.call(
            SLOW,
            window,
            cx,
            move |session| lock(session).save_checked(&request),
            move |this, result, window, cx| {
                this.applying = false;
                this.epoch += 1;
                match result.and_then(|result| result) {
                    Ok(Saved::Ask(risk)) => this.confirm_overwrite = Some(risk),
                    Ok(Saved::Done { kind, copy }) => this.saved(config, kind, copy, window, cx),
                    Err(error) => this.fail_with(&error),
                }
            },
        )
        .detach();
    }

    fn saved(
        &mut self,
        config: Config,
        kind: BackendKind,
        copy: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(editor) = &mut self.editor {
            editor.mark_saved(config);
        }
        if let Some(status) = &mut self.status
            && let Some(error) = status.config_error.take()
        {
            status.warnings.retain(|warning| *warning != error);
        }
        self.conflict = false;
        self.message = Some(Message {
            text: match copy {
                Some(path) => self.lang.saved_with_backup(&path),
                None => self.lang.applied().into(),
            },
            error: false,
        });
        // A daemon took it before the monitor noticed one: stay with it, or the
        // refresh would go back to the file.
        if kind == BackendKind::Ipc && !self.link_up {
            self.link_up = true;
            self.wake_monitor();
        }
        self.refresh(window, cx);
    }

    fn wake_monitor(&self) {
        if let Some(wake) = &self.wake {
            // It only fails once the monitor is gone.
            let _ = wake.send(());
        }
    }

    fn revert(&mut self, cx: &mut Context<Self>) {
        self.left_change = None;
        self.edit(cx, Editor::revert);
        self.left_change = None;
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
        if self.starting {
            return;
        }
        self.starting = true;
        self.service_error = None;
        self.call(
            STARTING,
            window,
            cx,
            |_| service::start(),
            |this, result, _, _| {
                this.starting = false;
                match result {
                    Ok(Ok(())) => {}
                    Ok(Err(error)) => this.service_error = Some(this.lang.start_error(&error)),
                    Err(error) => this.fail_with(&error),
                }
                this.wake_monitor();
            },
        )
        .detach();
        cx.notify();
    }

    fn query_autostart(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.call(
            SLOW,
            window,
            cx,
            |_| service::autostart(),
            |this, result, _, _| this.autostart = result.ok().flatten(),
        )
        .detach();
    }

    /// The switch shows what the system reports once the change is done.
    fn set_autostart(&mut self, on: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.service_error = None;
        if self.demo {
            self.autostart = Some(on);
            cx.notify();
            return;
        }
        self.call(
            SLOW,
            window,
            cx,
            move |_| service::set_autostart(on),
            |this, result, window, cx| {
                if let Err(error) = result
                    .map_err(|e| this.lang.backend_error(&e))
                    .and_then(|r| r)
                {
                    this.service_error = Some(format!("{} {error}", this.lang.autostart_failed()));
                }
                this.query_autostart(window, cx);
            },
        )
        .detach();
    }

    /// Switch the window to `language`, or to the system's, and remember it.
    fn set_language(
        &mut self,
        language: Option<Lang>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.language = language;
        self.lang = language.unwrap_or_else(Lang::from_env);
        window.set_window_title(self.lang.window_title());
        gpui_component::set_locale(self.lang.code());
        // Dropdowns and placeholders keep the text they were created with.
        self.widgets = Widgets::default();
        self.message.take_if(|message| !message.error);
        if let Some(path) = &self.language_path
            && let Err(error) = language::save(path, language)
        {
            self.fail(format!("{} {error}", self.lang.language_not_saved()));
        }
        cx.notify();
    }

    fn identify(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(kind) = self.kind else { return };
        if self.capturing {
            return;
        }
        self.capturing = true;
        self.identified = None;
        self.message = None;
        let watch = CaptureState::new();
        self.capture_watch = Some(watch.clone());
        let request = watch.clone();
        let done = watch.clone();
        self.call(
            Duration::from_millis(CAPTURE_MS.into()) + SLOW,
            window,
            cx,
            move |_| {
                if CaptureState::is_cancelled(&request) {
                    return Ok(None);
                }
                let (mut backend, cancel) = connect_for_capture(kind)?;
                if !CaptureState::register(&request, cancel) {
                    return Ok(None);
                }
                backend.capture_button(CAPTURE_MS)
            },
            move |this, result, window, cx| {
                let current = this
                    .capture_watch
                    .as_ref()
                    .is_some_and(|watch| Arc::ptr_eq(watch, &done));
                if current {
                    this.capture_watch = None;
                    this.capturing = false;
                }
                if !current || CaptureState::is_cancelled(&done) {
                    return;
                }
                match result.and_then(|result| result) {
                    Ok(Some(button)) => {
                        this.identified = Some(button);
                        this.light_up(cx);
                        this.add_button(button, window, cx);
                    }
                    Ok(None) => this.fail(this.lang.identify_timeout().into()),
                    Err(error) => this.fail_with(&error),
                }
            },
        )
        .detach();
        cx.notify();
    }

    /// Light the identified row long enough to find it, then fade it out.
    fn light_up(&mut self, cx: &mut Context<Self>) {
        self.glow = 1.;
        self._fade = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(GLOW).await;
            for step in (0..FADE_STEPS).rev() {
                cx.background_executor().timer(FADE / FADE_STEPS).await;
                let faded = this.update(cx, |this, cx| {
                    this.glow = step as f32 / FADE_STEPS as f32;
                    cx.notify();
                });
                if faded.is_err() {
                    break;
                }
            }
        });
    }

    pub(super) fn cancel_capture(&mut self) {
        if let Some(watch) = &self.capture_watch {
            CaptureState::cancel(watch);
        }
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

    /// Keep a row for `button` until the window closes, and scroll to it.
    fn reveal(&mut self, button: Button) {
        self.added.insert(button);
        self.reveal_row(button);
    }

    fn reveal_row(&mut self, button: Button) {
        let Some(editor) = &self.editor else { return };
        let rows = editor.visible_buttons(&self.added);
        if let Some(index) = rows.iter().position(|&b| b == button) {
            self.table_scroll.scroll_to_item(index);
        }
    }

    /// The "Common shortcuts" menu: fill the binding with a ready-made action.
    fn use_preset(&mut self, button: Button, preset: Preset, cx: &mut Context<Self>) {
        self.edit(cx, |editor| {
            editor.set_action(button, Some(preset.action()))
        });
        self.widgets.forget_kind(button);
        self.widgets.forget_parameters(button);
        self.recording = None;
    }

    /// The key list at `target`, if it still holds keys.
    fn keys(&mut self, target: KeyTarget) -> Option<&mut Vec<Key>> {
        match (
            self.editor.as_mut()?.action_mut(target.button)?,
            target.step,
        ) {
            (Action::Keys { keys, .. }, None) => Some(keys),
            (Action::Sequence { steps, .. }, Some(step)) => match steps.get_mut(step)? {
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

/// What the Left button does in each layer of Default.
fn default_left(editor: &Editor) -> Vec<Option<Action>> {
    editor.draft.profiles[0]
        .layers
        .iter()
        .map(|layer| layer.bindings.get(&Button::Left).cloned())
        .collect()
}

/// Keyboard layout names as XKB and Windows give them.
fn is_spanish(layout: &str) -> bool {
    layout.contains("Spanish") || layout.contains("Latin American")
}

#[cfg(test)]
mod tests;
