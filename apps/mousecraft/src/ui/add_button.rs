//! The "Add button…" panel: capture it from the mouse or pick it from a list.

use gpui::prelude::FluentBuilder;
use gpui::{
    AnyElement, AppContext, Context, Entity, FocusHandle, Focusable, InteractiveElement,
    IntoElement, ParentElement, StatefulInteractiveElement, Styled, Subscription, Window, div, px,
};
use gpui_component::button::{Button as Btn, ButtonVariants};
use gpui_component::input::{Escape, Input, InputEvent, InputState};
use gpui_component::{ActiveTheme, Disableable, FocusTrapElement, Sizable};
use mousecraft_core::{Button, Key};

use super::SettingsView;
use super::view::{column, row};
use crate::model::ALL_KEYS;

pub struct AddPanel {
    search: Entity<InputState>,
    focus: FocusHandle,
    _search: Subscription,
}

impl SettingsView {
    pub(super) fn open_add_button(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.stop_recording(cx);
        self.message = None;
        let placeholder = self.lang.search_buttons();
        let search = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        let subscription = cx.subscribe_in(
            &search,
            window,
            |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::Change => cx.notify(),
                InputEvent::PressEnter { .. } => {
                    if let Some(&first) = this.addable(cx).first() {
                        this.add_button(first, window, cx);
                    }
                }
                _ => {}
            },
        );
        search.focus_handle(cx).focus(window, cx);
        self.add_panel = Some(AddPanel {
            search,
            focus: cx.focus_handle(),
            _search: subscription,
        });
        cx.notify();
    }

    pub(super) fn close_add_button(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.add_panel = None;
        self.cancel_capture();
        self.focus.focus(window, cx);
        cx.notify();
    }

    /// What has no row yet and matches the search: mouse buttons, then keys,
    /// the ones mice use first.
    pub(super) fn addable(&self, cx: &Context<Self>) -> Vec<Button> {
        let (Some(panel), Some(editor)) = (&self.add_panel, &self.editor) else {
            return Vec::new();
        };
        let shown = editor.visible_buttons(&self.added);
        let search = panel.search.read(cx).value().trim().to_lowercase();
        let is_f13_up = |key: &Key| (Key::F13..=Key::F24).contains(key);
        let keys = ALL_KEYS
            .iter()
            .filter(|k| is_f13_up(k))
            .chain(ALL_KEYS.iter().filter(|k| !is_f13_up(k)))
            .map(|&k| Button::Key(k));
        Button::ALL
            .into_iter()
            .chain(keys)
            .filter(|b| !shown.contains(b))
            .filter(|&b| self.lang.button(b).to_lowercase().contains(&search))
            .collect()
    }

    /// Give `button` a row, show it, and close the panel.
    pub(super) fn add_button(
        &mut self,
        button: Button,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.reveal(button);
        if self.add_panel.is_some() {
            self.close_add_button(window, cx);
        }
    }

    pub(super) fn add_button_panel(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let lang = self.lang;
        let buttons = self.addable(cx);
        let panel = self.add_panel.as_ref()?;
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let empty = buttons.is_empty();
        let list: Vec<_> = buttons
            .into_iter()
            .map(|button| {
                let name = lang.button(button);
                Btn::new(("add", button.index()))
                    .small()
                    .ghost()
                    .flex_shrink_0()
                    .accessibility_label(name.clone())
                    .child(div().flex_1().child(name))
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.add_button(button, window, cx)),
                    )
            })
            .collect();
        let body =
            column()
                .id("add-panel")
                .w(px(460.))
                .h(px(520.))
                .max_h_full()
                .p_4()
                .rounded_lg()
                .border_1()
                .border_color(theme.border)
                .bg(theme.background)
                .shadow_lg()
                .child(div().text_lg().child(lang.add_button_title()))
                .child(
                    Btn::new("capture")
                        .primary()
                        .label(if self.capturing {
                            lang.identifying()
                        } else {
                            lang.press_on_mouse()
                        })
                        .disabled(self.capturing || self.status.is_none())
                        .on_click(cx.listener(|this, _, window, cx| this.identify(window, cx))),
                )
                .children(self.message.as_ref().filter(|m| m.error).map(|m| {
                    div()
                        .text_sm()
                        .text_color(theme.danger)
                        .child(m.text.clone())
                }))
                .child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .child(lang.keyboard_note()),
                )
                .child(
                    Input::new(&panel.search)
                        .small()
                        .aria_label(lang.search_buttons()),
                )
                .child(
                    column()
                        .id("add-list")
                        .flex_1()
                        .min_h_0()
                        .gap_0p5()
                        .overflow_y_scroll()
                        .when(empty, |this| {
                            this.child(div().text_sm().text_color(muted).child(lang.no_matches()))
                        })
                        .children(list),
                )
                .child(row().justify_end().child(
                    Btn::new("close-add").label(lang.close()).on_click(
                        cx.listener(|this, _, window, cx| this.close_add_button(window, cx)),
                    ),
                ))
                .focus_trap("add-panel-trap", &panel.focus);

        Some(
            div()
                .id("add-backdrop")
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .p_6()
                .bg(theme.overlay)
                .occlude()
                .on_action(
                    cx.listener(|this, _: &Escape, window, cx| this.close_add_button(window, cx)),
                )
                .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, window, cx| {
                    if event.keystroke.key == "escape" {
                        this.close_add_button(window, cx);
                    }
                }))
                .child(body)
                .into_any_element(),
        )
    }
}
