//! The macro editor under a table row, and the recorder panel.

use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::prelude::FluentBuilder;
use gpui::{
    AnyElement, App, Context, Div, FocusHandle, InteractiveElement, IntoElement, KeyUpEvent,
    Keystroke, Modifiers, ModifiersChangedEvent, MouseButton, MouseDownEvent, MouseUpEvent,
    NavigationDirection, ParentElement, ScrollStrategy, SharedString, Styled, Subscription,
    TextRun, Window, div, font, px, size,
};
use gpui_component::button::{Button as Btn, ButtonVariants};
use gpui_component::select::Select;
use gpui_component::switch::Switch;
use gpui_component::{
    ActiveTheme, Disableable, FocusTrapElement, IconName, Sizable, VirtualListScrollHandle,
    v_virtual_list,
};
use mousecraft_core::config::{Action, ScrollDirection, SequenceStep};
use mousecraft_core::{Button, Key};

use super::view::{column, id, position, row, targets};
use super::widgets::WidgetId;
use super::{KeyTarget, SettingsView};
use crate::model::recorder::{RECORD_LIMIT_MS, Recorder, Recording};
use crate::model::{
    ALL_KEYS, MAX_CHORD_KEYS, MAX_DELAY_MS, MAX_STEPS, Place, RunMode, StepEdit, StepKind,
    parse_delay, recorded_key,
};
use crate::strings::Lang;

/// Height of a step row whose content fits on one line.
const ROW: f32 = 34.;
/// The step list scrolls beyond this height.
const LIST: f32 = 290.;

/// Width of everything in the window beside the keys of a step.
const BESIDE_KEYS: f32 = 628.;

/// Size of a text of `rem` size that wraps at `room`.
fn text_size(text: &str, rem: f32, room: f32, window: &Window, cx: &App) -> (f32, f32) {
    let size = window.rem_size() * rem;
    let run = TextRun {
        len: text.len(),
        font: font(cx.theme().font_family.clone()),
        color: cx.theme().foreground,
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let line_height = (size * 1.62).ceil();
    let text = SharedString::from(text.to_owned());
    window
        .text_system()
        .shape_text(text, size, &[run], Some(px(room)), None)
        .unwrap_or_default()
        .iter()
        .map(|line| line.size(line_height))
        .fold((0., 0.), |(width, height), line| {
            (
                f32::max(width, line.width.into()),
                height + f32::from(line.height),
            )
        })
}

/// Height of the row of a chord. Rows of the virtual list have a fixed height,
/// so this works out in advance where `key_editor` wraps.
fn chord_height(
    lang: Lang,
    keys: &[Key],
    recording: bool,
    unrecordable: bool,
    window: &Window,
    cx: &App,
) -> f32 {
    const XS: f32 = 0.75;
    const SM: f32 = 0.875;
    const GAP: f32 = 8.;
    let room = f32::from(window.viewport_size().width) - BESIDE_KEYS;
    let text = |text: &str, rem| text_size(text, rem, room, window, cx);

    // The same items in the same order as `key_editor`, with the padding and
    // border of the buttons.
    let mut items = Vec::new();
    if keys.is_empty() {
        items.push(text(lang.no_keys(), SM));
    }
    for &key in keys {
        items.push((text(&format!("{} ×", lang.key(key)), XS).0 + 11., 20.));
    }
    let record = if recording {
        lang.recording()
    } else {
        lang.record()
    };
    items.extend([(text(record, SM).0 + 19., 24.), (24., 24.)]);
    if keys.len() >= MAX_CHORD_KEYS {
        items.push(text(lang.chord_full(), XS));
    }

    let mut height = 0.;
    let (mut used, mut tallest) = (0., 0.);
    for (width, tall) in items {
        if used > 0. && used + GAP + width > room {
            height += tallest + GAP;
            (used, tallest) = (0., 0.);
        }
        used += if used > 0. { GAP + width } else { width };
        tallest = f32::max(tallest, tall);
    }
    height += tallest;
    if recording {
        height += GAP + text(lang.record_hint(), XS).1;
        if unrecordable {
            height += GAP + text(lang.unrecordable(), SM).1;
        }
    }
    // The row has a little padding.
    f32::max(ROW, height + 10.)
}

pub struct MacroRecorder {
    pub button: Button,
    /// Tells the time limit of one recording from the next.
    session: u64,
    focus: FocusHandle,
    started: Instant,
    pub state: RecorderState,
    _focus_out: Subscription,
}

pub enum RecorderState {
    Listening(Recorder),
    Done(Recording),
}

fn modifiers(modifiers: &Modifiers, shift: bool) -> [bool; 4] {
    [modifiers.control, modifiers.alt, shift, modifiers.platform]
}

fn mouse_button(button: MouseButton) -> Button {
    match button {
        MouseButton::Left => Button::Left,
        MouseButton::Right => Button::Right,
        MouseButton::Middle => Button::Middle,
        MouseButton::Navigate(NavigationDirection::Back) => Button::Back,
        MouseButton::Navigate(NavigationDirection::Forward) => Button::Forward,
    }
}

impl SettingsView {
    /// The steps of the macro bound to `button`.
    pub(super) fn steps(&self, button: Button) -> Option<&[SequenceStep]> {
        match self.editor.as_ref()?.action(button)? {
            Action::Sequence { steps, .. } => Some(steps),
            _ => None,
        }
    }

    /// Change the step list of the macro bound to `button`.
    fn edit_steps(
        &mut self,
        button: Button,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut Vec<SequenceStep>),
    ) {
        self.edit(cx, |editor| {
            if let Some(Action::Sequence { steps, .. }) = editor.action_mut(button) {
                change(steps);
            }
        });
        self.widgets.forget_parameters(button);
        self.recording = None;
    }

    pub(super) fn step_edit(&mut self, button: Button, edit: StepEdit, cx: &mut Context<Self>) {
        let mut at = None;
        self.edit_steps(button, cx, |steps| at = edit.apply(steps));
        if let Some(at) = at {
            let mut follow = |name| {
                // The row takes the focus when it is drawn, so it must be in view.
                self.step_focus = Some((button, name, at));
                self.step_scroll.scroll_to_item(at, ScrollStrategy::Top);
            };
            match edit {
                StepEdit::Up(_) => follow("step-up"),
                StepEdit::Down(_) => follow("step-down"),
                StepEdit::Insert(_) | StepEdit::Duplicate(_) => {
                    self.step_scroll.scroll_to_item(at, ScrollStrategy::Center);
                }
                StepEdit::Remove(_) => {}
            }
        }
    }

    pub(super) fn toggle_macro(&mut self, button: Button, cx: &mut Context<Self>) {
        self.recording = None;
        if self.open_macro == Some(button) {
            self.widgets.forget_parameters(button);
            self.open_macro = None;
        } else {
            self.open_macro_editor(button);
        }
        cx.notify();
    }

    /// Open the editor under the row of `button` and bring the row into view.
    pub(super) fn open_macro_editor(&mut self, button: Button) {
        if let Some(previous) = self.open_macro
            && previous != button
        {
            self.widgets.forget_parameters(previous);
        }
        self.open_macro = Some(button);
        self.step_scroll = VirtualListScrollHandle::new();
        self.reveal_row(button);
    }

    /// The summary and the editor button shown in the table row.
    pub(super) fn macro_summary(&mut self, button: Button, cx: &mut Context<Self>) -> Div {
        let lang = self.lang;
        let Some(Action::Sequence {
            steps,
            playback,
            times,
            ..
        }) = self.editor.as_ref().and_then(|e| e.action(button))
        else {
            return row();
        };
        let mode = RunMode::of(*playback, *times, self.counting == Some(button));
        let summary = lang.macro_summary(steps.len(), mode, *times);
        let open = self.open_macro == Some(button);
        let label = if open {
            lang.close_editor()
        } else {
            lang.edit_macro()
        };
        row()
            .h(px(24.))
            .child(div().flex_1().min_w_0().truncate().text_sm().child(summary))
            .child(
                Btn::new(id("edit-macro", button, 0))
                    .small()
                    .flex_shrink_0()
                    .debug_selector(|| "edit-macro".into())
                    .label(label)
                    .accessibility_label(format!("{label}: {}", lang.button(button)))
                    .on_click(cx.listener(move |this, _, _, cx| this.toggle_macro(button, cx))),
            )
    }

    fn run_controls(&mut self, button: Button, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let lang = self.lang;
        let Some(Action::Sequence {
            playback,
            times,
            gap_ms,
            ..
        }) = self.editor.as_ref().and_then(|e| e.action(button))
        else {
            return row();
        };
        let (times, gap_ms) = (*times, *gap_ms);
        let mode = RunMode::of(*playback, times, self.counting == Some(button));
        let modes = self.dropdown(
            WidgetId::Playback(button),
            || {
                RunMode::ALL
                    .iter()
                    .map(|&m| lang.run_mode(m).into())
                    .collect()
            },
            position(&RunMode::ALL, &mode),
            window,
            cx,
            move |this, picked, _, cx| {
                let mode = RunMode::ALL[picked];
                this.counting = (mode == RunMode::Times).then_some(button);
                this.edit(cx, |editor| {
                    if let Some(action) = editor.action_mut(button) {
                        mode.apply(action);
                    }
                });
                this.widgets.forget_parameters(button);
            },
        );
        let caption = |text: &'static str, cx: &Context<Self>| {
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(text)
        };
        let mut controls = row().flex_wrap().child(caption(lang.playback(), cx)).child(
            div().w(px(190.)).child(
                Select::new(&modes)
                    .small()
                    .accessibility_label(lang.playback()),
            ),
        );
        let mut fields = Vec::new();
        if mode == RunMode::Times {
            fields.push((WidgetId::Times(button), times, 1..=1000, lang.times()));
        }
        if mode.has_pause() {
            fields.push((
                WidgetId::Gap(button),
                gap_ms,
                0..=MAX_DELAY_MS,
                lang.pause_between(),
            ));
        }
        for (field, value, range, label) in fields {
            let input = self.input(
                field,
                &value.to_string(),
                label,
                window,
                cx,
                move |this, text, cx| {
                    let Some(value) = parse_delay(text).filter(|v| range.contains(v)) else {
                        this.widgets.invalid.insert(field);
                        cx.notify();
                        return;
                    };
                    this.widgets.invalid.remove(&field);
                    this.edit(cx, |editor| {
                        if let Some(Action::Sequence { times, gap_ms, .. }) =
                            editor.action_mut(button)
                        {
                            match field {
                                WidgetId::Times(_) => *times = value,
                                _ => *gap_ms = value,
                            }
                        }
                    });
                },
            );
            let invalid = self.widgets.invalid.contains(&field);
            controls = controls
                .child(caption(label, cx))
                .child(
                    div().w(px(80.)).child(
                        gpui_component::input::Input::new(&input)
                            .small()
                            .aria_label(label),
                    ),
                )
                .when(invalid, |this| {
                    this.child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().danger)
                            .child(lang.invalid_number()),
                    )
                });
        }
        controls
    }

    fn step_height(
        &self,
        button: Button,
        index: usize,
        step: &SequenceStep,
        window: &Window,
        cx: &App,
    ) -> f32 {
        let SequenceStep::Keys { keys } = step else {
            return ROW;
        };
        let target = KeyTarget {
            button,
            step: Some(index),
        };
        chord_height(
            self.lang,
            keys,
            self.recording == Some(target),
            self.unrecordable,
            window,
            cx,
        )
    }

    pub(super) fn macro_editor(
        &mut self,
        button: Button,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let lang = self.lang;
        let controls = self.run_controls(button, window, cx);
        let steps = self.steps(button).unwrap_or_default();
        let count = steps.len();
        let heights: Vec<f32> = steps
            .iter()
            .enumerate()
            .map(|(i, s)| self.step_height(button, i, s, window, cx))
            .collect();
        let height = heights.iter().sum::<f32>().min(LIST);
        let sizes = Rc::new(
            heights
                .into_iter()
                .map(|h| size(px(100.), px(h)))
                .collect::<Vec<_>>(),
        );
        let layer = self.editor.as_ref().map(|e| e.layer_index());
        let error = self.invalid_here().and_then(|invalid| match invalid.place {
            Place::Binding {
                layer: at,
                button: b,
                step,
            } if Some(at) == layer && b == button => Some((step, invalid)),
            _ => None,
        });
        let broken = error.as_ref().and_then(|(step, _)| *step);

        let list = v_virtual_list(
            cx.entity(),
            id("steps", button, 0),
            sizes,
            move |this, range, window, cx| {
                range
                    .map(|index| this.step_row(button, index, broken, window, cx))
                    .collect()
            },
        )
        .track_scroll(&self.step_scroll);

        let theme = cx.theme();
        column()
            .ml_2()
            .p_2()
            .gap_2()
            .border_1()
            .rounded_md()
            .border_color(theme.border)
            .child(
                row()
                    .flex_wrap()
                    .gap_3()
                    .child(
                        Btn::new(id("macro-record", button, 0))
                            .small()
                            .primary()
                            .label(lang.record_macro())
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_recorder(button, window, cx)
                            })),
                    )
                    .child(controls),
            )
            .when(count == 0, |this| {
                this.child(
                    div()
                        .text_sm()
                        .text_color(theme.muted_foreground)
                        .child(lang.no_steps()),
                )
            })
            .when(count > 0, |this| {
                this.child(div().h(px(height)).w_full().child(list))
            })
            .children(error.map(|(step, invalid)| {
                let message = lang.invalid_message(&invalid);
                let text = match step {
                    Some(step) => format!("{}: {message}", lang.step_number(step + 1)),
                    None => message,
                };
                div().text_xs().text_color(theme.danger).child(text)
            }))
            .child(
                row().child(
                    Btn::new(id("step-add", button, 0))
                        .small()
                        .icon(IconName::Plus)
                        .label(lang.add_step())
                        .disabled(count >= MAX_STEPS)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let end = this.steps(button).map_or(0, <[_]>::len);
                            this.step_edit(button, StepEdit::Insert(end), cx);
                        })),
                ),
            )
    }

    fn step_row(
        &mut self,
        button: Button,
        index: usize,
        broken: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let lang = self.lang;
        let Some(steps) = self.steps(button) else {
            return div();
        };
        let count = steps.len();
        let Some(step) = steps.get(index).cloned() else {
            return div();
        };
        let height = self.step_height(button, index, &step, window, cx);
        let kind = StepKind::of(&step);
        let kinds = self.dropdown(
            WidgetId::StepKind(button, index),
            || {
                StepKind::ALL
                    .iter()
                    .map(|&k| lang.step_kind(k).into())
                    .collect()
            },
            position(&StepKind::ALL, &kind),
            window,
            cx,
            move |this, picked, _, cx| {
                let kind = StepKind::ALL[picked];
                this.edit_steps(button, cx, |steps| {
                    if let Some(step) = steps.get_mut(index)
                        && StepKind::of(step) != kind
                    {
                        *step = kind.build();
                    }
                });
            },
        );
        let parameter = self.step_parameter(button, index, &step, window, cx);
        let pending_focus = self.step_focus;
        let mut action =
            |name: &'static str, icon: IconName, label: &'static str, edit: StepEdit| {
                let handle = window
                    .use_keyed_state(id(name, button, index), cx, |_, cx| cx.focus_handle())
                    .read(cx)
                    .clone();
                if pending_focus == Some((button, name, index)) {
                    handle.focus(window, cx);
                }
                Btn::new(id(name, button, index))
                    .xsmall()
                    .ghost()
                    .track_focus(&handle)
                    .icon(icon)
                    .tooltip(label)
                    .accessibility_label(format!("{label}: {}", lang.step_number(index + 1)))
                    .on_click(cx.listener(move |this, _, _, cx| this.step_edit(button, edit, cx)))
            };
        let buttons = row()
            .gap_0p5()
            .flex_shrink_0()
            .child(
                action(
                    "step-up",
                    IconName::ArrowUp,
                    lang.move_up(),
                    StepEdit::Up(index),
                )
                .disabled(index == 0),
            )
            .child(
                action(
                    "step-down",
                    IconName::ArrowDown,
                    lang.move_down(),
                    StepEdit::Down(index),
                )
                .disabled(index + 1 >= count),
            )
            .child(
                action(
                    "step-insert",
                    IconName::Plus,
                    lang.insert_below(),
                    StepEdit::Insert(index + 1),
                )
                .disabled(count >= MAX_STEPS),
            )
            .child(
                action(
                    "step-duplicate",
                    IconName::Copy,
                    lang.duplicate(),
                    StepEdit::Duplicate(index),
                )
                .disabled(count >= MAX_STEPS),
            )
            .child(action(
                "step-remove",
                IconName::Close,
                lang.remove(),
                StepEdit::Remove(index),
            ));
        if pending_focus.is_some_and(|(b, name, i)| {
            b == button && i == index && matches!(name, "step-up" | "step-down")
        }) {
            self.step_focus = None;
        }
        let theme = cx.theme();
        row()
            .debug_selector(|| "step-row".into())
            .items_start()
            .w_full()
            .h(px(height))
            .overflow_hidden()
            .py_1()
            .when(broken == Some(index), |this| {
                this.border_l_2().border_color(theme.danger)
            })
            .child(
                div()
                    .w(px(34.))
                    .flex_shrink_0()
                    .pl_1()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child((index + 1).to_string()),
            )
            .child(
                div().w(px(150.)).flex_shrink_0().child(
                    Select::new(&kinds)
                        .small()
                        .accessibility_label(lang.step_number(index + 1)),
                ),
            )
            .child(div().flex_1().min_w_0().child(parameter))
            .child(buttons)
    }

    fn step_parameter(
        &mut self,
        button: Button,
        index: usize,
        step: &SequenceStep,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let lang = self.lang;
        match step {
            SequenceStep::Keys { keys } => {
                let target = KeyTarget {
                    button,
                    step: Some(index),
                };
                self.key_editor(target, keys, window, cx)
            }
            SequenceStep::KeyDown { key } | SequenceStep::KeyUp { key } => {
                let select = self.dropdown(
                    WidgetId::StepKey(button, index),
                    || ALL_KEYS.iter().map(|&k| lang.key(k).into()).collect(),
                    position(&ALL_KEYS, key),
                    window,
                    cx,
                    move |this, picked, _, cx| {
                        this.edit(cx, |editor| {
                            if let Some(Action::Sequence { steps, .. }) = editor.action_mut(button)
                                && let Some(
                                    SequenceStep::KeyDown { key } | SequenceStep::KeyUp { key },
                                ) = steps.get_mut(index)
                            {
                                *key = ALL_KEYS[picked];
                            }
                        });
                    },
                );
                row().child(div().w(px(140.)).child(Select::new(&select).small()))
            }
            SequenceStep::Click { button: clicked }
            | SequenceStep::ButtonDown { button: clicked }
            | SequenceStep::ButtonUp { button: clicked } => {
                let select = self.dropdown(
                    WidgetId::StepButton(button, index),
                    || targets().iter().map(|&b| lang.button(b).into()).collect(),
                    position(&targets(), clicked),
                    window,
                    cx,
                    move |this, picked, _, cx| {
                        this.edit(cx, |editor| {
                            if let Some(Action::Sequence { steps, .. }) = editor.action_mut(button)
                                && let Some(
                                    SequenceStep::Click { button }
                                    | SequenceStep::ButtonDown { button }
                                    | SequenceStep::ButtonUp { button },
                                ) = steps.get_mut(index)
                            {
                                *button = targets()[picked];
                            }
                        });
                    },
                );
                row().child(div().w(px(180.)).child(Select::new(&select).small()))
            }
            SequenceStep::Wheel { direction, notches } => {
                let wheel = [
                    (ScrollDirection::Up, Button::WheelUp),
                    (ScrollDirection::Down, Button::WheelDown),
                    (ScrollDirection::Left, Button::WheelLeft),
                    (ScrollDirection::Right, Button::WheelRight),
                ];
                let select = self.dropdown(
                    WidgetId::StepButton(button, index),
                    || wheel.iter().map(|&(_, b)| lang.button(b).into()).collect(),
                    wheel.iter().position(|(d, _)| d == direction),
                    window,
                    cx,
                    move |this, picked, _, cx| {
                        this.edit(cx, |editor| {
                            if let Some(Action::Sequence { steps, .. }) = editor.action_mut(button)
                                && let Some(SequenceStep::Wheel { direction, .. }) =
                                    steps.get_mut(index)
                            {
                                *direction = wheel[picked].0;
                            }
                        });
                    },
                );
                self.step_number_field(button, index, *notches, lang.notches(), "", window, cx)
                    .child(div().w(px(150.)).child(Select::new(&select).small()))
            }
            SequenceStep::Delay { ms } => {
                self.step_number_field(button, index, *ms, lang.delay_ms(), "ms", window, cx)
            }
        }
    }

    /// The number of a delay or wheel step.
    #[allow(clippy::too_many_arguments)]
    fn step_number_field(
        &mut self,
        button: Button,
        index: usize,
        value: u32,
        label: &'static str,
        unit: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let lang = self.lang;
        let field = WidgetId::StepDelay(button, index);
        let input = self.input(
            field,
            &value.to_string(),
            label,
            window,
            cx,
            move |this, text, cx| {
                let wheel = matches!(
                    this.steps(button).and_then(|s| s.get(index)),
                    Some(SequenceStep::Wheel { .. })
                );
                let value = parse_delay(text).filter(|n| {
                    if wheel {
                        (1..=100).contains(n)
                    } else {
                        *n <= MAX_DELAY_MS
                    }
                });
                let Some(value) = value else {
                    this.widgets.invalid.insert(field);
                    cx.notify();
                    return;
                };
                this.widgets.invalid.remove(&field);
                this.edit(cx, |editor| {
                    if let Some(Action::Sequence { steps, .. }) = editor.action_mut(button)
                        && let Some(
                            SequenceStep::Delay { ms: number }
                            | SequenceStep::Wheel {
                                notches: number, ..
                            },
                        ) = steps.get_mut(index)
                    {
                        *number = value;
                    }
                });
            },
        );
        let invalid = self.widgets.invalid.contains(&field);
        row()
            .child(
                div().w(px(90.)).child(
                    gpui_component::input::Input::new(&input)
                        .small()
                        .aria_label(label),
                ),
            )
            .when(!unit.is_empty(), |this| {
                this.child(div().text_sm().child(unit))
            })
            .when(invalid, |this| {
                this.child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().danger)
                        .child(lang.invalid_number()),
                )
            })
    }

    pub(super) fn open_recorder(
        &mut self,
        button: Button,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.recording = None;
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let focus_out = cx.on_focus_out(&focus, window, |this, _, window, cx| {
            this.finish_recording(window, cx)
        });
        self.recordings += 1;
        let session = self.recordings;
        self.recorder = Some(MacroRecorder {
            button,
            session,
            focus,
            started: Instant::now(),
            state: RecorderState::Listening(Recorder::default()),
            _focus_out: focus_out,
        });
        cx.spawn_in(window, async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(RECORD_LIMIT_MS))
                .await;
            this.update_in(cx, |this, window, cx| {
                if this.recorder.as_ref().is_some_and(|r| r.session == session) {
                    this.finish_recording(window, cx);
                }
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// The recorder, while it listens, and the time in its recording.
    fn listening(&mut self) -> Option<(&mut Recorder, u64)> {
        let recorder = self.recorder.as_mut()?;
        let now = recorder.started.elapsed().as_millis() as u64;
        match &mut recorder.state {
            RecorderState::Listening(recorder) => Some((recorder, now)),
            RecorderState::Done(_) => None,
        }
    }

    pub(super) fn is_listening(&self) -> bool {
        matches!(
            &self.recorder,
            Some(MacroRecorder {
                state: RecorderState::Listening(_),
                ..
            })
        )
    }

    /// A key went down while the recorder listens.
    pub(super) fn macro_key_down(
        &mut self,
        keystroke: &Keystroke,
        shift: bool,
        spanish: bool,
        cx: &mut Context<Self>,
    ) {
        let held = keystroke.modifiers;
        let Some((recorder, now)) = self.listening() else {
            return;
        };
        recorder.modifiers(modifiers(&held, shift), now);
        let recorded = recorded_key(
            &keystroke.key,
            keystroke.key_char.as_deref(),
            shift,
            held.control || held.platform,
            spanish,
        );
        match recorded {
            Some((key, _)) => recorder.key_down(&keystroke.key, key, now),
            None => recorder.unmapped(keystroke.key_char.as_deref().unwrap_or(&keystroke.key)),
        }
        cx.notify();
    }

    fn macro_key_up(&mut self, keystroke: &Keystroke, spanish: bool, cx: &mut Context<Self>) {
        let key: Option<Key> = recorded_key(
            &keystroke.key,
            keystroke.key_char.as_deref(),
            keystroke.modifiers.shift,
            true,
            spanish,
        )
        .map(|(key, _)| key);
        if let Some((recorder, now)) = self.listening() {
            recorder.key_up(&keystroke.key, key, now);
            cx.notify();
        }
    }

    /// Stop listening. With nothing to ask about, the steps go straight into
    /// an empty macro.
    pub(super) fn finish_recording(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let timing = self.record_timing;
        let Some(recorder) = self.recorder.as_mut() else {
            return;
        };
        let now = recorder.started.elapsed().as_millis() as u64;
        let RecorderState::Listening(listening) = &mut recorder.state else {
            return;
        };
        let done = std::mem::take(listening).finish(now, timing);
        let button = recorder.button;
        let straight = !done.steps.is_empty() && done.unmapped.is_empty() && !done.truncated;
        recorder.state = RecorderState::Done(done);
        if straight && self.steps(button).is_some_and(<[_]>::is_empty) {
            self.use_recording(false, window, cx);
        }
        cx.notify();
    }

    /// Put the recorded steps in the macro, after or instead of its steps.
    pub(super) fn use_recording(
        &mut self,
        append: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(button) = self.recorder.as_ref().map(|r| r.button) else {
            return;
        };
        let count = match self.recorder.as_ref().map(|r| &r.state) {
            Some(RecorderState::Done(done)) => done.steps.len(),
            _ => return,
        };
        let existing = self.steps(button).map_or(0, <[_]>::len);
        if append && existing + count > MAX_STEPS {
            let room = MAX_STEPS.saturating_sub(existing);
            self.notice = Some(self.lang.append_overflow(room));
            cx.notify();
            return;
        }
        let Some(recorder) = self.recorder.as_mut() else {
            return;
        };
        let RecorderState::Done(done) = &mut recorder.state else {
            return;
        };
        let steps = std::mem::take(&mut done.steps);
        let first = if append { existing } else { 0 };
        self.edit_steps(button, cx, |old| {
            if !append {
                old.clear();
            }
            old.extend(steps);
        });
        self.step_scroll.scroll_to_item(first, ScrollStrategy::Top);
        self.close_recorder(window, cx);
    }

    pub(super) fn close_recorder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.recorder = None;
        self.focus.focus(window, cx);
        self.apply_pending_snapshot(window, cx);
        cx.notify();
    }

    pub(super) fn recorder_panel(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let lang = self.lang;
        let recorder = self.recorder.as_ref()?;
        let button = recorder.button;
        let existing = self.steps(button).map_or(0, <[_]>::len);
        let theme = cx.theme();
        let (muted, warning, border) = (theme.muted_foreground, theme.warning, theme.border);

        let body = column()
            .id("recorder")
            .debug_selector(|| "recorder-panel".into())
            .w(px(520.))
            .gap_3()
            .p_4()
            .rounded_lg()
            .border_1()
            .border_color(border)
            .bg(theme.background)
            .shadow_lg()
            .track_focus(&recorder.focus)
            .child(div().text_lg().child(format!(
                "{} · {}",
                lang.record_title(),
                lang.button(button)
            )));
        let body = match &recorder.state {
            RecorderState::Listening(listening) => {
                let events = listening.len();
                let unmapped = listening.unmapped_keys();
                body.on_key_up(cx.listener(|this, event: &KeyUpEvent, _, cx| {
                    let spanish = super::is_spanish(cx.keyboard_layout().name());
                    this.macro_key_up(&event.keystroke, spanish, cx);
                }))
                .on_modifiers_changed(cx.listener(|this, event: &ModifiersChangedEvent, _, cx| {
                    let held = event.modifiers;
                    if let Some((recorder, now)) = this.listening() {
                        recorder.modifiers(modifiers(&held, held.shift), now);
                        cx.notify();
                    }
                }))
                .child(
                    column()
                        .id("click-pad")
                        .debug_selector(|| "click-pad".into())
                        .h(px(120.))
                        .items_center()
                        .justify_center()
                        .border_2()
                        .border_dashed()
                        .rounded_md()
                        .border_color(theme.primary)
                        .child(lang.recorded_so_far(events))
                        .child(
                            div()
                                .px_4()
                                .text_sm()
                                .text_color(muted)
                                .child(lang.record_click_here()),
                        )
                        .on_any_mouse_down(cx.listener(|this, event: &MouseDownEvent, _, cx| {
                            if let Some((recorder, now)) = this.listening() {
                                recorder.button_down(mouse_button(event.button), now);
                                cx.notify();
                            }
                        })),
                )
                .when(!unmapped.is_empty(), |this| {
                    this.child(
                        div()
                            .text_sm()
                            .text_color(warning)
                            .child(lang.not_recorded(unmapped)),
                    )
                })
                .child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .child(lang.record_limits()),
                )
                .child(
                    row()
                        .child(
                            Switch::new("record-timing")
                                .label(lang.record_timing())
                                .checked(self.record_timing)
                                .on_click(cx.listener(|this, on: &bool, _, cx| {
                                    this.record_timing = *on;
                                    cx.notify();
                                })),
                        )
                        .child(div().flex_1())
                        .child(
                            Btn::new("stop-recording")
                                .danger()
                                .label(lang.stop_recording())
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.finish_recording(window, cx)
                                })),
                        ),
                )
            }
            RecorderState::Done(done) => {
                let count = done.steps.len();
                let overflow = count > 0 && existing > 0 && existing + count > MAX_STEPS;
                let summary = if count == 0 {
                    lang.nothing_recorded().to_string()
                } else {
                    lang.macro_summary(count, RunMode::Once, 1)
                        .split(',')
                        .next()
                        .unwrap_or_default()
                        .to_string()
                };
                let choices = row()
                    .justify_end()
                    .child(
                        Btn::new("discard-recording")
                            .ghost()
                            .label(lang.discard())
                            .on_click(
                                cx.listener(|this, _, window, cx| this.close_recorder(window, cx)),
                            ),
                    )
                    .child(
                        Btn::new("record-again")
                            .label(lang.record_again())
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_recorder(button, window, cx)
                            })),
                    )
                    .when(count > 0 && existing > 0, |this| {
                        this.child(
                            Btn::new("append-steps")
                                .label(lang.append_steps())
                                .disabled(overflow)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.use_recording(true, window, cx)
                                })),
                        )
                    })
                    .when(count > 0, |this| {
                        this.child(
                            Btn::new("replace-steps")
                                .primary()
                                .label(if existing > 0 {
                                    lang.replace_steps()
                                } else {
                                    lang.apply()
                                })
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.use_recording(false, window, cx)
                                })),
                        )
                    });
                body.child(div().child(summary))
                    .when(!done.unmapped.is_empty(), |this| {
                        this.child(
                            div()
                                .text_sm()
                                .text_color(warning)
                                .child(lang.not_recorded(&done.unmapped)),
                        )
                    })
                    .when(done.truncated, |this| {
                        this.child(
                            div()
                                .text_sm()
                                .text_color(warning)
                                .child(lang.recording_truncated()),
                        )
                    })
                    .when(overflow, |this| {
                        this.child(
                            div()
                                .text_sm()
                                .text_color(warning)
                                .child(lang.append_overflow(MAX_STEPS.saturating_sub(existing))),
                        )
                    })
                    .child(choices)
            }
        };

        Some(
            div()
                .id("recorder-backdrop")
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .p_6()
                .bg(theme.overlay)
                .occlude()
                // A button held on the pad may be released anywhere.
                .capture_any_mouse_up(cx.listener(|this, event: &MouseUpEvent, _, cx| {
                    if let Some((recorder, now)) = this.listening() {
                        recorder.button_up(mouse_button(event.button), now);
                        cx.notify();
                    }
                }))
                .child(body.focus_trap("recorder-trap", &recorder.focus))
                .into_any_element(),
        )
    }
}
