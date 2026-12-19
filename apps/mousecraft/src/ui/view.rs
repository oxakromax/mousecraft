//! Layout: header, profile list, layer tabs, button table, footer.

use gpui::prelude::FluentBuilder;
use gpui::{
    AnyElement, ClickEvent, Context, Div, Hsla, InteractiveElement, IntoElement, ParentElement,
    Render, SharedString, StatefulInteractiveElement, Styled, Window, div, px,
};
use gpui_component::button::{Button as Btn, ButtonVariants};
use gpui_component::input::{Escape, Input};
use gpui_component::select::Select;
use gpui_component::slider::Slider;
use gpui_component::switch::Switch;
use gpui_component::{ActiveTheme, Disableable, FocusTrapElement, Selectable, Sizable};
use mousecraft_core::config::{
    Action, AppMatch, KeyMode, ScrollDirection, ScrollMode, SequenceStep,
};
use mousecraft_core::{Button, Key};

use super::widgets::WidgetId;
use super::{KeyTarget, SettingsView};
use crate::backend::{BackendKind, Risk};
use crate::model::{
    ALL_KEYS, ActionKind, Invalid, MAX_STEPS, Place, ScrollField, StepKind, join_command,
    parse_delay, recent_entry, split_command,
};

const DIRECTIONS: [ScrollDirection; 4] = [
    ScrollDirection::Up,
    ScrollDirection::Down,
    ScrollDirection::Left,
    ScrollDirection::Right,
];
const SCROLL_MODES: [ScrollMode; 2] = [ScrollMode::Smooth, ScrollMode::Steps];
const KEY_MODES: [KeyMode; 2] = [KeyMode::Tap, KeyMode::Hold];

/// Mouse buttons an action can press (wheel directions are not buttons).
fn targets() -> Vec<Button> {
    Button::ALL.into_iter().filter(|b| !b.is_wheel()).collect()
}

fn position<T: PartialEq>(list: &[T], value: &T) -> Option<usize> {
    list.iter().position(|item| item == value)
}

fn row() -> Div {
    div().flex().flex_row().items_center().gap_2()
}

fn column() -> Div {
    div().flex().flex_col().gap_2()
}

fn id(name: &str, button: Button, index: usize) -> SharedString {
    format!("{name}-{button:?}-{index}").into()
}

/// An inline validation message.
fn problem(text: String, color: Hsla) -> Div {
    div().text_xs().text_color(color).child(text)
}

impl SettingsView {
    /// What the draft has wrong in the selected profile.
    fn invalid_here(&self) -> Option<Invalid> {
        let editor = self.editor.as_ref()?;
        editor
            .invalid()
            .filter(|i| i.profile == Some(editor.profile_index()))
    }

    /// The invalid-file and warning boxes under the header.
    fn banners(&mut self, cx: &mut Context<Self>) -> Div {
        let lang = self.lang;
        let theme = cx.theme();
        let (danger, warning) = (theme.danger, theme.warning);
        let status = self.status.as_ref();
        let config_error = status.and_then(|s| s.config_error.clone());
        // The daemon lists the config error among the warnings too.
        let warnings: Vec<String> = status
            .map(|s| s.warnings.as_slice())
            .unwrap_or_default()
            .iter()
            .filter(|w| Some(*w) != config_error.as_ref())
            .cloned()
            .collect();
        let banner = |color: Hsla| {
            column()
                .mx_4()
                .mt_3()
                .p_3()
                .gap_1()
                .border_2()
                .rounded_md()
                .border_color(color)
                .text_sm()
        };
        let confirm = self.confirm_overwrite.map(|risk| {
            let question = match risk {
                Risk::Invalid => lang.confirm_overwrite(),
                Risk::Changed => lang.confirm_changed(),
            };
            row()
                .flex_wrap()
                .child(div().child(question))
                .child(
                    Btn::new("overwrite")
                        .small()
                        .danger()
                        .label(lang.overwrite())
                        .on_click(cx.listener(|this, _, window, cx| this.overwrite(window, cx))),
                )
                .child(
                    Btn::new("keep-file")
                        .small()
                        .ghost()
                        .label(lang.cancel())
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.confirm_overwrite = None;
                            cx.notify();
                        })),
                )
        });
        let left = self.left_change.as_ref().map(|change| {
            banner(danger)
                .child(
                    div()
                        .text_color(danger)
                        .child(lang.left_warning(change.layer + 1)),
                )
                .child(
                    row()
                        .child(
                            Btn::new("keep-left")
                                .small()
                                .danger()
                                .label(lang.keep_change())
                                .on_click(cx.listener(|this, _, _, cx| this.keep_left(cx))),
                        )
                        .child(
                            Btn::new("undo-left")
                                .small()
                                .label(lang.undo())
                                .on_click(cx.listener(|this, _, _, cx| this.undo_left(cx))),
                        ),
                )
        });
        // Under the reason the daemon gives, when there is one.
        let mut confirm = confirm;
        let rejected = config_error.map(|error| {
            banner(danger)
                .child(div().text_color(danger).child(lang.config_error()))
                .child(div().child(error))
                .children(confirm.take())
        });
        div()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .children(rejected)
            .children(confirm.map(|confirm| banner(warning).child(confirm)))
            .children(left)
            .when(!warnings.is_empty(), |this| {
                this.child(
                    banner(warning).child(
                        column()
                            .id("warnings")
                            .max_h(px(140.))
                            .overflow_y_scroll()
                            .gap_1()
                            .child(div().text_color(warning).child(lang.warnings()))
                            .children(warnings.into_iter().map(|text| div().child(text))),
                    ),
                )
            })
    }

    fn header(&mut self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let lang = self.lang;
        let theme = cx.theme();
        let (dot, state) = match self.kind {
            _ if self.overdue > 0 || self.unresponsive => (theme.warning, lang.not_responding()),
            None => (theme.muted_foreground, lang.loading()),
            Some(BackendKind::Ipc) => (theme.success, lang.connected()),
            Some(BackendKind::File) => (theme.danger, lang.not_running()),
            Some(BackendKind::Demo) => (theme.success, lang.demo_mode()),
        };
        let muted = theme.muted_foreground;
        let border = theme.border;
        let danger = theme.danger;
        let active = self.status.as_ref().map(|status| {
            let app = status
                .active_app
                .as_ref()
                .map_or(lang.no_active_app(), |app| app.process_name.as_str());
            format!(
                "{}: {app} → {} · {}",
                lang.active(),
                status.active_profile,
                lang.layer_number(status.active_layer, "")
            )
        });
        column()
            .px_4()
            .py_3()
            .border_b_1()
            .border_color(border)
            .child(
                row()
                    .gap_3()
                    .child(div().size(px(10.)).rounded_full().bg(dot))
                    .child(state)
                    .children(active.map(|text| div().text_color(muted).text_sm().child(text)))
                    .child(div().flex_1())
                    .when(self.kind == Some(BackendKind::File), |this| {
                        this.child(
                            Btn::new("start-daemon")
                                .small()
                                .label(if self.starting {
                                    lang.starting()
                                } else {
                                    lang.start_daemon()
                                })
                                .disabled(self.starting)
                                .on_click(
                                    cx.listener(|this, _, window, cx| {
                                        this.start_daemon(window, cx)
                                    }),
                                ),
                        )
                    })
                    .children(self.status.as_ref().map(|status| {
                        Switch::new("pause")
                            .label(match self.pause_pending {
                                Some(true) => lang.pausing(),
                                Some(false) => lang.resuming(),
                                None => lang.pause(),
                            })
                            .checked(status.paused)
                            .disabled(self.pause_pending.is_some())
                            .on_click(cx.listener(|this, paused: &bool, window, cx| {
                                this.set_paused(*paused, window, cx)
                            }))
                    }))
                    .children(self.autostart.map(|on| {
                        Switch::new("autostart")
                            .label(lang.start_at_login())
                            .checked(on)
                            .on_click(cx.listener(|this, on: &bool, window, cx| {
                                this.set_autostart(*on, window, cx)
                            }))
                    })),
            )
            .children(
                self.service_error
                    .clone()
                    .map(|text| div().text_sm().text_color(danger).child(text)),
            )
    }

    fn profile_list(&mut self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let lang = self.lang;
        let Some(editor) = &self.editor else {
            return div();
        };
        let broken = editor.invalid().and_then(|i| i.profile);
        let danger = cx.theme().danger;
        let rows: Vec<AnyElement> = editor
            .draft
            .profiles
            .iter()
            .enumerate()
            .map(|(index, profile)| {
                let item = Btn::new(("profile", index))
                    .ghost()
                    .selected(index == editor.profile_index())
                    .accessibility_label(profile.name.clone())
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(profile.name.clone()),
                    )
                    .when(broken == Some(index), |this| {
                        this.child(div().text_color(danger).child("⚠"))
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.edit(cx, |editor| editor.select_profile(index));
                        this.reset_widgets();
                    }));
                row()
                    .child(div().flex_1().min_w_0().flex().flex_col().child(item))
                    .when(index > 0, |this| {
                        this.child(
                            Switch::new(("profile-enabled", index))
                                .accessibility_label(format!(
                                    "{}: {}",
                                    lang.enabled(),
                                    profile.name
                                ))
                                .checked(profile.enabled)
                                .on_click(cx.listener(move |this, on: &bool, _, cx| {
                                    let on = *on;
                                    this.edit(cx, |editor| {
                                        editor.draft.profiles[index].enabled = on
                                    });
                                })),
                        )
                    })
                    .into_any_element()
            })
            .collect();
        let can_delete = editor.can_delete_profile();

        column()
            .w(px(240.))
            .flex_shrink_0()
            .p_3()
            .border_r_1()
            .border_color(cx.theme().border)
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(lang.profiles()),
            )
            .child(
                column()
                    .id("profiles")
                    .flex_1()
                    .min_h_0()
                    .gap_1()
                    .overflow_y_scroll()
                    .children(rows),
            )
            .child(
                Btn::new("add-profile")
                    .primary()
                    .label(lang.add_profile())
                    .on_click(cx.listener(|this, _, window, cx| this.open_new_profile(window, cx))),
            )
            .child(
                row()
                    .child(
                        Btn::new("duplicate")
                            .small()
                            .label(lang.duplicate())
                            .on_click(cx.listener(|this, _, _, cx| {
                                let lang = this.lang;
                                this.edit(cx, |editor| {
                                    let name = lang.copy_name(&editor.profile().name);
                                    editor.duplicate_profile(&name);
                                });
                                this.reset_widgets();
                            })),
                    )
                    .child(
                        Btn::new("delete")
                            .small()
                            .label(lang.delete())
                            .disabled(!can_delete)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.edit(cx, |editor| editor.delete_profile());
                                this.reset_widgets();
                            })),
                    ),
            )
    }

    /// Name, app match entries and inheritance of the selected app profile.
    fn profile_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<Div> {
        let lang = self.lang;
        let editor = self.editor.as_ref()?;
        if editor.profile_index() == 0 {
            return None;
        }
        let shadowed = editor.shadowed_by().map(str::to_string);
        let profile = editor.profile();
        let name = profile.name.clone();
        let inherit = profile.inherit_default;
        let matches = profile.matches.clone();
        let invalid = self.invalid_here();
        let danger = cx.theme().danger;
        let at = |place: Place| {
            invalid
                .as_ref()
                .filter(|i| i.place == place)
                .map(|i| problem(i.message.clone(), danger))
        };

        let name_input = self.input(
            WidgetId::ProfileName,
            &name,
            lang.profile_name(),
            window,
            cx,
            |this, value, cx| {
                let value = value.to_string();
                this.edit(cx, |editor| editor.profile_mut().name = value);
            },
        );

        let mut entries = Vec::new();
        let count = matches.len();
        for (index, entry) in matches.into_iter().enumerate() {
            type Field = fn(&mut AppMatch) -> &mut Option<String>;
            let fields: [(WidgetId, Option<String>, &'static str, Field); 3] = [
                (
                    WidgetId::Process(index),
                    entry.process,
                    lang.process(),
                    |m| &mut m.process,
                ),
                (
                    WidgetId::Class(index),
                    entry.class,
                    lang.window_class(),
                    |m| &mut m.class,
                ),
                (
                    WidgetId::Title(index),
                    entry.title_contains,
                    lang.title_contains(),
                    |m| &mut m.title_contains,
                ),
            ];
            let mut line = row();
            for (widget, value, placeholder, field) in fields {
                let input = self.input(
                    widget,
                    value.as_deref().unwrap_or_default(),
                    placeholder,
                    window,
                    cx,
                    move |this, value, cx| {
                        let value = value.trim();
                        let value = (!value.is_empty()).then(|| value.to_string());
                        this.edit(cx, |editor| {
                            if let Some(entry) = editor.profile_mut().matches.get_mut(index) {
                                *field(entry) = value;
                            }
                        });
                    },
                );
                line = line.child(div().flex_1().child(Input::new(&input).small()));
            }
            if count > 1 {
                line = line.child(
                    Btn::new(("remove-match", index))
                        .small()
                        .ghost()
                        .label(lang.remove())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.edit(cx, |editor| {
                                editor.profile_mut().matches.remove(index);
                            });
                            this.reset_widgets();
                        })),
                );
            }
            entries.push(line);
        }

        Some(
            column()
                .child(
                    row()
                        .gap_3()
                        .child(
                            column()
                                .gap_1()
                                .w(px(260.))
                                .child(Input::new(&name_input).small())
                                .children(at(Place::Name)),
                        )
                        .child(
                            Switch::new("inherit")
                                .label(lang.inherit_default())
                                .checked(inherit)
                                .on_click(cx.listener(|this, on: &bool, _, cx| {
                                    let on = *on;
                                    this.edit(cx, |editor| {
                                        editor.profile_mut().inherit_default = on
                                    });
                                })),
                        )
                        .child(div().flex_1())
                        .child(
                            Btn::new("add-match")
                                .small()
                                .ghost()
                                .label(lang.add_match())
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.edit(cx, |editor| {
                                        editor.profile_mut().matches.push(AppMatch::default())
                                    });
                                })),
                        ),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(lang.applies_to()),
                )
                .children(entries)
                .children(at(Place::Matches))
                .children(
                    shadowed.map(|winner| problem(lang.shadowed_by(&winner), cx.theme().warning)),
                ),
        )
    }

    fn layer_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<Div> {
        let lang = self.lang;
        let editor = self.editor.as_ref()?;
        let selected = editor.layer_index();
        let names: Vec<String> = editor
            .profile()
            .layers
            .iter()
            .map(|l| l.name.clone())
            .collect();
        let can_add = editor.can_add_layer();
        let can_remove = editor.can_remove_layer();
        let name = names[selected].clone();
        let broken = match self.invalid_here().map(|i| i.place) {
            Some(Place::Binding { layer, .. }) => Some(layer),
            _ => None,
        };

        let name_input = self.input(
            WidgetId::LayerName,
            &name,
            lang.layer_number(selected + 1, ""),
            window,
            cx,
            |this, value, cx| {
                let value = value.to_string();
                this.edit(cx, |editor| editor.layer_mut().name = value);
            },
        );

        let tabs = names.iter().enumerate().map(|(index, name)| {
            Btn::new(("layer", index))
                .small()
                .when(index != selected, |this| this.ghost())
                .when(index == selected, |this| this.primary())
                .label(if broken == Some(index) {
                    format!("⚠ {}", lang.layer_number(index + 1, name))
                } else {
                    lang.layer_number(index + 1, name)
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.edit(cx, |editor| editor.select_layer(index));
                    this.reset_widgets();
                }))
        });
        let tabs = row().flex_wrap().gap_1().children(tabs.collect::<Vec<_>>());

        let confirm = self.confirm_remove_layer.then(|| {
            row()
                .flex_wrap()
                .child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().warning)
                        .child(lang.inherited_shift()),
                )
                .child(
                    Btn::new("confirm-remove-layer")
                        .small()
                        .label(lang.confirm_remove())
                        .on_click(cx.listener(|this, _, _, cx| this.remove_layer(true, cx))),
                )
                .child(
                    Btn::new("keep-layer")
                        .small()
                        .ghost()
                        .label(lang.cancel())
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.confirm_remove_layer = false;
                            cx.notify();
                        })),
                )
        });
        let bar = row()
            .flex_wrap()
            .child(tabs)
            .child(
                Btn::new("add-layer")
                    .small()
                    .ghost()
                    .label(lang.add_layer())
                    .disabled(!can_add)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.edit(cx, |editor| editor.add_layer());
                        this.reset_widgets();
                    })),
            )
            .child(div().flex_1())
            .child(div().w(px(180.)).child(Input::new(&name_input).small()))
            .child(
                Btn::new("remove-layer")
                    .small()
                    .ghost()
                    .label(lang.remove_layer())
                    .disabled(!can_remove)
                    .on_click(cx.listener(|this, _, _, cx| this.remove_layer(false, cx))),
            );
        Some(column().child(bar).children(confirm))
    }

    fn table(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let lang = self.lang;
        let muted = cx.theme().muted_foreground;
        let head = row()
            .px_2()
            .gap_3()
            .text_sm()
            .text_color(muted)
            .child(
                div()
                    .w(px(140.))
                    .flex_shrink_0()
                    .child(lang.button_column()),
            )
            .child(
                div()
                    .w(px(230.))
                    .flex_shrink_0()
                    .child(lang.action_column()),
            );

        let mut rows = Vec::new();
        for button in Button::ALL {
            rows.push(self.binding_row(button, window, cx));
        }

        column().flex_1().min_h_0().child(head).child(
            div()
                .id("bindings")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .children(rows),
        )
    }

    fn binding_row(&mut self, button: Button, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let lang = self.lang;
        let action = self.editor.as_ref().and_then(|e| e.action(button)).cloned();
        let kind = ActionKind::of(action.as_ref());
        let kinds = self.dropdown(
            WidgetId::Kind(button),
            || {
                ActionKind::ALL
                    .iter()
                    .map(|&k| lang.action(k).into())
                    .collect()
            },
            position(&ActionKind::ALL, &kind),
            window,
            cx,
            move |this, index, _, cx| {
                this.edit(cx, |editor| {
                    editor.set_action_kind(button, ActionKind::ALL[index])
                });
                this.widgets.forget_parameters(button);
                this.recording = None;
            },
        );
        let parameters = action.map(|action| self.parameters(button, &action, window, cx));

        let layer = self.editor.as_ref().map(|e| e.layer_index());
        let rejected = self
            .invalid_here()
            .filter(|i| {
                matches!(i.place, Place::Binding { layer: at, button: b }
                    if Some(at) == layer && b == button)
            })
            .map(|i| problem(i.message, cx.theme().danger));

        let theme = cx.theme();
        let identified = self.identified == Some(button);
        row()
            .items_start()
            .gap_3()
            .px_2()
            .py_1()
            .border_b_1()
            .border_color(theme.border)
            .when(identified, |this| this.bg(theme.accent))
            .child(
                div()
                    .w(px(140.))
                    .flex_shrink_0()
                    .h(px(24.))
                    .flex()
                    .items_center()
                    .when(kind == ActionKind::Unset, |this| {
                        this.text_color(theme.muted_foreground)
                    })
                    .child(lang.button(button)),
            )
            .child(
                div().w(px(230.)).flex_shrink_0().child(
                    Select::new(&kinds)
                        .small()
                        .accessibility_label(lang.button(button)),
                ),
            )
            .child(
                column()
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    .children(parameters)
                    .children(rejected),
            )
    }

    /// The inline editor for the parameters of `action`.
    fn parameters(
        &mut self,
        button: Button,
        action: &Action,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let lang = self.lang;
        match action {
            Action::Default | Action::Disabled | Action::LayerNext => row(),
            Action::Button { button: target } | Action::DoubleClick { button: target } => {
                let target = *target;
                let select = self.dropdown(
                    WidgetId::TargetButton(button),
                    || targets().iter().map(|&b| lang.button(b).into()).collect(),
                    position(&targets(), &target),
                    window,
                    cx,
                    move |this, index, _, cx| {
                        this.edit(cx, |editor| {
                            if let Some(
                                Action::Button { button: target }
                                | Action::DoubleClick { button: target },
                            ) = editor.action_mut(button)
                            {
                                *target = targets()[index];
                            }
                        });
                    },
                );
                row().child(div().w(px(200.)).child(Select::new(&select).small()))
            }
            Action::Keys { keys, mode } => {
                let mode = *mode;
                let modes = self.dropdown(
                    WidgetId::KeyMode(button),
                    || KEY_MODES.iter().map(|&m| lang.key_mode(m).into()).collect(),
                    position(&KEY_MODES, &mode),
                    window,
                    cx,
                    move |this, index, _, cx| {
                        this.edit(cx, |editor| {
                            if let Some(Action::Keys { mode, .. }) = editor.action_mut(button) {
                                *mode = KEY_MODES[index];
                            }
                        });
                    },
                );
                let target = KeyTarget { button, step: None };
                self.key_editor(target, keys, window, cx)
                    .child(div().w(px(200.)).child(Select::new(&modes).small()))
            }
            Action::Scroll {
                direction, mode, ..
            } => {
                let (direction, mode) = (*direction, *mode);
                let directions = self.dropdown(
                    WidgetId::Direction(button),
                    || {
                        DIRECTIONS
                            .iter()
                            .map(|&d| lang.direction(d).into())
                            .collect()
                    },
                    position(&DIRECTIONS, &direction),
                    window,
                    cx,
                    move |this, index, _, cx| {
                        this.edit(cx, |editor| {
                            if let Some(Action::Scroll { direction, .. }) =
                                editor.action_mut(button)
                            {
                                *direction = DIRECTIONS[index];
                            }
                        });
                    },
                );
                let modes = self.dropdown(
                    WidgetId::ScrollMode(button),
                    || {
                        SCROLL_MODES
                            .iter()
                            .map(|&m| lang.scroll_mode(m).into())
                            .collect()
                    },
                    position(&SCROLL_MODES, &mode),
                    window,
                    cx,
                    move |this, index, _, cx| {
                        this.edit(cx, |editor| {
                            if let Some(Action::Scroll { mode, .. }) = editor.action_mut(button) {
                                *mode = SCROLL_MODES[index];
                            }
                        });
                    },
                );
                let fields: &[(ScrollField, &str, &str)] = match mode {
                    ScrollMode::Smooth => &[
                        (ScrollField::Speed, lang.speed(), lang.unit_speed()),
                        (ScrollField::MaxSpeed, lang.max_speed(), lang.unit_speed()),
                        (
                            ScrollField::Acceleration,
                            lang.acceleration(),
                            lang.unit_accel(),
                        ),
                        (ScrollField::Inertia, lang.inertia(), "ms"),
                        (ScrollField::Rate, lang.rate(), "Hz"),
                    ],
                    ScrollMode::Steps => &[
                        (ScrollField::Steps, lang.steps(), ""),
                        (ScrollField::Repeat, lang.repeat(), "ms"),
                    ],
                };
                let mut sliders = div().flex().flex_row().flex_wrap().gap_x_4().gap_y_1();
                for &(field, label, unit) in fields {
                    let value = field.get(action).unwrap_or_default();
                    let number_id = WidgetId::ScrollNumber(button, field);
                    let state = self.slider(
                        WidgetId::Scroll(button, field),
                        field.slider_range(),
                        value,
                        window,
                        cx,
                        move |this, value, cx| {
                            this.widgets.invalid.remove(&number_id);
                            this.edit(cx, |editor| {
                                if let Some(action) = editor.action_mut(button) {
                                    field.set(action, value);
                                }
                            });
                        },
                    );
                    let number =
                        self.number(number_id, value, window, cx, move |this, text, cx| {
                            match field.parse(text) {
                                Some(value) => {
                                    this.widgets.invalid.remove(&number_id);
                                    // Setting the text from the slider also lands here.
                                    let current = this
                                        .editor
                                        .as_ref()
                                        .and_then(|e| field.get(e.action(button)?));
                                    if current != Some(value) {
                                        this.edit(cx, |editor| {
                                            if let Some(action) = editor.action_mut(button) {
                                                field.set_typed(action, value);
                                            }
                                        });
                                    }
                                }
                                None => {
                                    this.widgets.invalid.insert(number_id);
                                }
                            }
                            cx.notify();
                        });
                    let caption = if unit.is_empty() {
                        label.to_string()
                    } else {
                        format!("{label} ({unit})")
                    };
                    let invalid = self.widgets.invalid.contains(&number_id);
                    sliders = sliders.child(
                        div()
                            .w(px(240.))
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(caption),
                            )
                            .child(
                                row()
                                    .child(div().flex_1().child(
                                        Slider::new(&state).accessibility_label(label.to_string()),
                                    ))
                                    .child(
                                        div()
                                            .w(px(72.))
                                            .child(Input::new(&number).small().aria_label(label)),
                                    ),
                            )
                            .when(invalid, |this| {
                                this.child(
                                    div()
                                        .text_xs()
                                        .text_color(cx.theme().danger)
                                        .child(lang.invalid_number()),
                                )
                            }),
                    );
                }
                column()
                    .child(
                        row()
                            .child(div().w(px(150.)).child(Select::new(&directions).small()))
                            .child(div().w(px(150.)).child(Select::new(&modes).small())),
                    )
                    .child(sliders)
            }
            Action::LayerHold { layer } | Action::LayerToggle { layer } => {
                let layer = *layer;
                let names: Vec<SharedString> = self
                    .editor
                    .iter()
                    .flat_map(|e| e.profile().layers.iter().enumerate())
                    .map(|(i, l)| lang.layer_number(i + 1, &l.name).into())
                    .collect();
                let select = self.dropdown(
                    WidgetId::LayerNumber(button),
                    || names,
                    layer.checked_sub(1),
                    window,
                    cx,
                    move |this, index, _, cx| {
                        this.edit(cx, |editor| {
                            if let Some(
                                Action::LayerHold { layer } | Action::LayerToggle { layer },
                            ) = editor.action_mut(button)
                            {
                                *layer = index + 1;
                            }
                        });
                    },
                );
                row().child(div().w(px(200.)).child(Select::new(&select).small()))
            }
            Action::Run { argv } => {
                let line = join_command(argv);
                let input = self.input(
                    WidgetId::Argv(button),
                    &line,
                    lang.program_hint(),
                    window,
                    cx,
                    move |this, value, cx| {
                        let value = split_command(value);
                        this.edit(cx, |editor| {
                            if let Some(Action::Run { argv }) = editor.action_mut(button) {
                                *argv = value;
                            }
                        });
                    },
                );
                row().child(
                    div()
                        .flex_1()
                        .child(Input::new(&input).small().aria_label(lang.program())),
                )
            }
            Action::Sequence { steps, .. } => self.sequence_editor(button, steps, window, cx),
        }
    }

    /// The chord as removable key caps, plus record, pick and clear.
    fn key_editor(
        &mut self,
        target: KeyTarget,
        keys: &[Key],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let lang = self.lang;
        let index = target.step.unwrap_or(0);
        let picker = self.dropdown(
            WidgetId::AddKey(target),
            || ALL_KEYS.iter().map(|&k| lang.key(k).into()).collect(),
            None,
            window,
            cx,
            move |this, picked, _, cx| {
                this.edit_keys(target, cx, |keys| {
                    if !keys.contains(&ALL_KEYS[picked]) {
                        keys.push(ALL_KEYS[picked]);
                    }
                });
                // Back to the placeholder for the next pick.
                this.widgets.forget_add_key(target);
            },
        );
        let recording = self.recording == Some(target);

        let caps: Vec<_> = keys
            .iter()
            .enumerate()
            .map(|(position, &key)| {
                Btn::new(SharedString::from(format!(
                    "cap-{:?}-{index}-{position}",
                    target.button
                )))
                .xsmall()
                .outline()
                .label(format!("{} ×", lang.key(key)))
                .accessibility_label(format!("{}: {}", lang.remove(), lang.key(key)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.edit_keys(target, cx, |keys| {
                        if position < keys.len() {
                            keys.remove(position);
                        }
                    });
                }))
            })
            .collect();

        let line = row()
            .flex_wrap()
            .when(keys.is_empty(), |this| {
                this.child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(lang.no_keys()),
                )
            })
            .children(caps)
            .child(
                Btn::new(id("record", target.button, index))
                    .small()
                    .when(recording, |this| this.primary())
                    .label(if recording {
                        lang.recording()
                    } else {
                        lang.record()
                    })
                    .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                        // No mouse went down for a keyboard click.
                        if matches!(event, ClickEvent::Keyboard(_)) {
                            this.recording_before_click = None;
                        }
                        this.toggle_recording(target, cx);
                    })),
            )
            .child(
                div()
                    .w(px(140.))
                    .child(Select::new(&picker).small().placeholder(lang.add_key())),
            )
            .when(!keys.is_empty(), |this| {
                this.child(
                    Btn::new(id("clear", target.button, index))
                        .small()
                        .ghost()
                        .label(lang.clear())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.edit_keys(target, cx, Vec::clear);
                        })),
                )
            });
        let unrecordable = recording && self.unrecordable;
        column().child(line).when(recording, |this| {
            this.child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(lang.record_hint()),
            )
            .when(unrecordable, |this| {
                this.child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().warning)
                        .child(lang.unrecordable()),
                )
            })
        })
    }

    /// Change the step list of the sequence bound to `button`.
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

    fn sequence_editor(
        &mut self,
        button: Button,
        steps: &[SequenceStep],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let lang = self.lang;
        let mut lines = column().gap_1();
        for (index, step) in steps.iter().enumerate() {
            let kind = StepKind::of(step);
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
            let parameter = match step {
                SequenceStep::Keys { keys } => {
                    let target = KeyTarget {
                        button,
                        step: Some(index),
                    };
                    self.key_editor(target, keys, window, cx)
                }
                SequenceStep::KeyDown { key } | SequenceStep::KeyUp { key } => {
                    let key = *key;
                    let select = self.dropdown(
                        WidgetId::StepKey(button, index),
                        || ALL_KEYS.iter().map(|&k| lang.key(k).into()).collect(),
                        position(&ALL_KEYS, &key),
                        window,
                        cx,
                        move |this, picked, _, cx| {
                            this.edit(cx, |editor| {
                                if let Some(Action::Sequence { steps, .. }) =
                                    editor.action_mut(button)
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
                    let clicked = *clicked;
                    let select = self.dropdown(
                        WidgetId::StepButton(button, index),
                        || targets().iter().map(|&b| lang.button(b).into()).collect(),
                        position(&targets(), &clicked),
                        window,
                        cx,
                        move |this, picked, _, cx| {
                            this.edit(cx, |editor| {
                                if let Some(Action::Sequence { steps, .. }) =
                                    editor.action_mut(button)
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
                                if let Some(Action::Sequence { steps, .. }) =
                                    editor.action_mut(button)
                                    && let Some(SequenceStep::Wheel { direction, .. }) =
                                        steps.get_mut(index)
                                {
                                    *direction = wheel[picked].0;
                                }
                            });
                        },
                    );
                    let input = self.input(
                        WidgetId::StepDelay(button, index),
                        &notches.to_string(),
                        lang.notches(),
                        window,
                        cx,
                        move |this, value, cx| {
                            let id = WidgetId::StepDelay(button, index);
                            let Some(value) = parse_delay(value).filter(|n| (1..=100).contains(n))
                            else {
                                this.widgets.invalid.insert(id);
                                cx.notify();
                                return;
                            };
                            this.widgets.invalid.remove(&id);
                            this.edit(cx, |editor| {
                                if let Some(Action::Sequence { steps, .. }) =
                                    editor.action_mut(button)
                                    && let Some(SequenceStep::Wheel { notches, .. }) =
                                        steps.get_mut(index)
                                {
                                    *notches = value;
                                }
                            });
                        },
                    );
                    let invalid = self
                        .widgets
                        .invalid
                        .contains(&WidgetId::StepDelay(button, index));
                    row()
                        .child(div().w(px(180.)).child(Select::new(&select).small()))
                        .child(
                            div()
                                .w(px(80.))
                                .child(Input::new(&input).small().aria_label(lang.notches())),
                        )
                        .when(invalid, |this| {
                            this.child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().danger)
                                    .child(lang.invalid_number()),
                            )
                        })
                }
                SequenceStep::Delay { ms } => {
                    let input = self.input(
                        WidgetId::StepDelay(button, index),
                        &ms.to_string(),
                        lang.delay_ms(),
                        window,
                        cx,
                        move |this, value, cx| {
                            let id = WidgetId::StepDelay(button, index);
                            let Some(value) = parse_delay(value) else {
                                this.widgets.invalid.insert(id);
                                cx.notify();
                                return;
                            };
                            this.widgets.invalid.remove(&id);
                            this.edit(cx, |editor| {
                                if let Some(Action::Sequence { steps, .. }) =
                                    editor.action_mut(button)
                                    && let Some(SequenceStep::Delay { ms }) = steps.get_mut(index)
                                {
                                    *ms = value;
                                }
                            });
                        },
                    );
                    let invalid = self
                        .widgets
                        .invalid
                        .contains(&WidgetId::StepDelay(button, index));
                    row()
                        .child(
                            div()
                                .w(px(100.))
                                .child(Input::new(&input).small().aria_label(lang.delay_ms())),
                        )
                        .child("ms")
                        .when(invalid, |this| {
                            this.child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().danger)
                                    .child(lang.invalid_number()),
                            )
                        })
                }
            };
            lines = lines.child(
                row()
                    .items_start()
                    .child(
                        div()
                            .w(px(150.))
                            .flex_shrink_0()
                            .child(Select::new(&kinds).small()),
                    )
                    .child(div().flex_1().min_w_0().child(parameter))
                    .child(
                        Btn::new(id("step-up", button, index))
                            .xsmall()
                            .ghost()
                            .label(lang.move_up())
                            .disabled(index == 0)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.edit_steps(button, cx, |steps| {
                                    if index > 0 && index < steps.len() {
                                        steps.swap(index - 1, index);
                                    }
                                });
                            })),
                    )
                    .child(
                        Btn::new(id("step-remove", button, index))
                            .xsmall()
                            .ghost()
                            .label(lang.remove())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.edit_steps(button, cx, |steps| {
                                    if index < steps.len() {
                                        steps.remove(index);
                                    }
                                });
                            })),
                    ),
            );
        }
        lines.child(
            row().child(
                Btn::new(id("step-add", button, 0))
                    .small()
                    .label(lang.add_step())
                    .disabled(steps.len() >= MAX_STEPS)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.edit_steps(button, cx, |steps| steps.push(StepKind::Keys.build()));
                    })),
            ),
        )
    }

    fn footer(&mut self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let lang = self.lang;
        let theme = cx.theme();
        let (danger, muted, warning, border) = (
            theme.danger,
            theme.muted_foreground,
            theme.warning,
            theme.border,
        );
        let dirty = self.editor.as_ref().is_some_and(|e| e.is_dirty());
        let invalid = !self.widgets.invalid.is_empty();
        let rejected = self.editor.as_ref().and_then(|e| {
            let invalid = e.invalid()?;
            let profile = invalid.profile.and_then(|i| e.draft.profiles.get(i));
            Some(lang.invalid(&invalid, profile.map(|p| p.name.as_str())))
        });

        // Most urgent first.
        let (text, color) = if let Some(error) = &self.load_error {
            let error = lang.backend_error(error);
            (format!("{} {error}", lang.load_failed()), danger)
        } else if let Some(message) = self.message.as_ref().filter(|m| m.error) {
            (message.text.clone(), danger)
        } else if invalid {
            (lang.invalid_number().into(), danger)
        } else if let Some(rejected) = rejected {
            (rejected, danger)
        } else if self.conflict {
            (lang.changed_outside().into(), warning)
        } else if self.applying {
            (lang.applying().into(), muted)
        } else if let Some(notice) = &self.notice {
            (notice.clone(), warning)
        } else if dirty {
            (lang.unsaved().into(), muted)
        } else {
            let saved = self.message.as_ref().map(|m| m.text.clone());
            (saved.unwrap_or_default(), muted)
        };
        let identified = self
            .identified
            .map(|button| format!("{} {}", lang.identified(), lang.button(button)));

        row()
            .gap_3()
            .px_4()
            .py_2()
            .border_t_1()
            .border_color(border)
            .child(
                Btn::new("identify")
                    .small()
                    .label(if self.capturing {
                        lang.identifying()
                    } else {
                        lang.identify()
                    })
                    .disabled(self.capturing || self.status.is_none())
                    .on_click(cx.listener(|this, _, window, cx| this.identify(window, cx))),
            )
            .children(identified.map(|text| div().text_sm().child(text)))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_sm()
                    .text_color(color)
                    .child(text),
            )
            .child(
                Btn::new("revert")
                    .label(lang.revert())
                    .disabled(!(dirty || invalid) || self.applying)
                    .on_click(cx.listener(|this, _, _, cx| this.revert(cx))),
            )
            .child(
                Btn::new("apply")
                    .primary()
                    .label(lang.apply())
                    .disabled(!self.can_apply())
                    .on_click(cx.listener(|this, _, window, cx| this.apply(window, cx))),
            )
    }

    fn new_profile_panel(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let lang = self.lang;
        let form = self.new_profile.as_ref()?;
        let theme = cx.theme();

        let recent: Vec<_> = form
            .recent
            .iter()
            .filter_map(|app| Some((recent_entry(app)?, app.title.clone().unwrap_or_default())))
            .enumerate()
            .map(|(index, ((name, entry), title))| {
                let label = format!("{name}  —  {title}");
                Btn::new(("recent", index))
                    .small()
                    .ghost()
                    .accessibility_label(label.clone())
                    .child(div().flex_1().min_w_0().truncate().child(label))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.add_profile(&name, entry.clone(), window, cx)
                    }))
            })
            .collect();

        let panel =
            column()
                .id("new-profile")
                .w(px(460.))
                .max_h_full()
                .overflow_y_scroll()
                .p_4()
                .rounded_lg()
                .border_1()
                .border_color(theme.border)
                .bg(theme.background)
                .shadow_lg()
                .child(div().text_lg().child(lang.new_profile_title()))
                .child(div().text_sm().text_color(theme.muted_foreground).child(
                    if recent.is_empty() {
                        lang.no_recent_apps()
                    } else {
                        lang.recent_apps()
                    },
                ))
                .children(recent)
                .child(
                    Input::new(&form.name)
                        .small()
                        .aria_label(lang.profile_name()),
                )
                .child(Input::new(&form.process).small().aria_label(lang.process()))
                .child(
                    Input::new(&form.class)
                        .small()
                        .aria_label(lang.window_class()),
                )
                .child(
                    Input::new(&form.title)
                        .small()
                        .aria_label(lang.title_contains()),
                )
                .children(
                    form.no_match
                        .then(|| problem(lang.needs_match().into(), theme.danger)),
                )
                .child(
                    row()
                        .justify_end()
                        .child(Btn::new("cancel-profile").label(lang.cancel()).on_click(
                            cx.listener(|this, _, window, cx| this.close_new_profile(window, cx)),
                        ))
                        .child(
                            Btn::new("create-profile")
                                .primary()
                                .label(lang.create())
                                .on_click(cx.listener(|this, _, window, cx| {
                                    let Some(form) = &this.new_profile else {
                                        return;
                                    };
                                    let text = |input: &gpui::Entity<_>| {
                                        let value = gpui_component::input::InputState::value(
                                            input.read(cx),
                                        )
                                        .trim()
                                        .to_string();
                                        (!value.is_empty()).then_some(value)
                                    };
                                    let entry = AppMatch {
                                        process: text(&form.process),
                                        class: text(&form.class),
                                        title_contains: text(&form.title),
                                    };
                                    if entry == AppMatch::default() {
                                        if let Some(form) = &mut this.new_profile {
                                            form.no_match = true;
                                        }
                                        cx.notify();
                                        return;
                                    }
                                    let name = text(&form.name).unwrap_or_default();
                                    this.add_profile(&name, entry, window, cx);
                                })),
                        ),
                )
                .focus_trap("new-profile-trap", &form.focus);

        Some(
            div()
                .id("new-profile-backdrop")
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .p_6()
                .bg(theme.overlay)
                .occlude()
                .on_action(
                    cx.listener(|this, _: &Escape, window, cx| this.close_new_profile(window, cx)),
                )
                .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, window, cx| {
                    if event.keystroke.key == "escape" {
                        this.close_new_profile(window, cx);
                    }
                }))
                .child(panel)
                .into_any_element(),
        )
    }
}

impl Render for SettingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let header = self.header(cx);
        let banners = self.banners(cx);
        let profiles = self.profile_list(cx);
        let settings = self.profile_settings(window, cx);
        let layers = self.layer_bar(window, cx);
        let table = self.editor.is_some().then(|| self.table(window, cx));
        let footer = self.footer(cx);
        let panel = self.new_profile_panel(cx);
        let theme = cx.theme();

        div()
            .track_focus(&self.focus)
            // Any click moves on from recording; Record itself starts it again.
            .capture_any_mouse_down(cx.listener(|this, _, _, cx| {
                this.recording_before_click = this.recording;
                this.stop_recording(cx);
            }))
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.background)
            .text_color(theme.foreground)
            .child(header)
            .child(banners)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_row()
                    .child(profiles)
                    .child(
                        column()
                            .flex_1()
                            .min_w_0()
                            .p_3()
                            .children(settings)
                            .children(layers)
                            .children(table),
                    ),
            )
            .child(footer)
            .children(panel)
    }
}
