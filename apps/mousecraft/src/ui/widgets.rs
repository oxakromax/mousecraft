//! Stateful input widgets. GPUI keeps a slider, dropdown or text field in an
//! entity, so they are created on first use and cached by what they edit.
//! `SettingsView::reset_widgets` drops them all when the draft changes under
//! them (profile or layer switch, revert, reload).

use std::collections::{HashMap, HashSet};

use gpui::{
    App, AppContext, Context, Entity, FocusHandle, Focusable, SharedString, Subscription, Window,
};
use gpui_component::IndexPath;
use gpui_component::input::{InputEvent, InputState};
use gpui_component::searchable_list::SearchableListItem;
use gpui_component::select::{SelectEvent, SelectState};
use gpui_component::slider::{SliderEvent, SliderState, SliderValue};
use mousecraft_core::{AppInfo, Button};

use super::SettingsView;
use crate::model::ScrollField;
use crate::strings::Lang;

/// One dropdown entry; `value` is its position in the list it was built from.
#[derive(Clone)]
pub struct Choice {
    title: SharedString,
    value: usize,
}

impl SearchableListItem for Choice {
    type Value = usize;

    fn title(&self) -> SharedString {
        self.title.clone()
    }

    fn value(&self) -> &usize {
        &self.value
    }
}

pub type Dropdown = SelectState<Vec<Choice>>;

/// What a cached widget edits, in the selected profile and layer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WidgetId {
    Kind(Button),
    TargetButton(Button),
    Direction(Button),
    ScrollMode(Button),
    KeyMode(Button),
    LayerNumber(Button),
    Scroll(Button, ScrollField),
    ScrollNumber(Button, ScrollField),
    Argv(Button),
    StepKind(Button, usize),
    StepKey(Button, usize),
    StepButton(Button, usize),
    StepDelay(Button, usize),
    Playback(Button),
    Times(Button),
    Gap(Button),
    ProfileName,
    Process(usize),
    Class(usize),
    Title(usize),
    LayerName,
}

impl WidgetId {
    /// The binding this widget is a parameter of.
    fn parameter_of(self) -> Option<Button> {
        match self {
            Self::TargetButton(b)
            | Self::Direction(b)
            | Self::ScrollMode(b)
            | Self::KeyMode(b)
            | Self::LayerNumber(b)
            | Self::Scroll(b, _)
            | Self::ScrollNumber(b, _)
            | Self::Argv(b)
            | Self::StepKind(b, _)
            | Self::StepKey(b, _)
            | Self::StepButton(b, _)
            | Self::StepDelay(b, _)
            | Self::Playback(b)
            | Self::Times(b)
            | Self::Gap(b) => Some(b),
            _ => None,
        }
    }
}

#[derive(Default)]
pub struct Widgets {
    dropdowns: HashMap<WidgetId, (Entity<Dropdown>, Subscription)>,
    sliders: HashMap<WidgetId, (Entity<SliderState>, Subscription)>,
    inputs: HashMap<WidgetId, (Entity<InputState>, Subscription)>,
    /// Number fields whose text is not a valid value. They block Apply.
    pub invalid: HashSet<WidgetId>,
}

impl Widgets {
    /// Forget the parameter widgets of one binding, after its action or its
    /// step list changed.
    pub fn forget_parameters(&mut self, button: Button) {
        let keep = |id: &WidgetId| id.parameter_of() != Some(button);
        self.dropdowns.retain(|id, _| keep(id));
        self.sliders.retain(|id, _| keep(id));
        self.inputs.retain(|id, _| keep(id));
        self.invalid.retain(keep);
    }

    /// Forget the widgets that keep a text of the app, after the language
    /// changed. A field with an invalid number still holds what was typed.
    pub fn forget_texts(&mut self) {
        self.dropdowns.clear();
        self.inputs.retain(|id, _| self.invalid.contains(id));
    }

    /// Forget the action menu of a binding that was not changed through it.
    pub fn forget_kind(&mut self, button: Button) {
        self.dropdowns.remove(&WidgetId::Kind(button));
    }

    /// The binding and macro step of an invalid number field, if any.
    pub fn invalid_place(&self) -> Option<(Button, Option<usize>)> {
        self.invalid
            .iter()
            .filter_map(|id| match *id {
                WidgetId::StepDelay(button, step) => Some((button, Some(step))),
                other => other.parameter_of().map(|button| (button, None)),
            })
            .min_by_key(|&(button, step)| (button, step))
    }

    #[cfg(test)]
    pub fn has_dropdown(&self, id: WidgetId) -> bool {
        self.dropdowns.contains_key(&id)
    }

    #[cfg(test)]
    pub fn has_slider(&self, id: WidgetId) -> bool {
        self.sliders.contains_key(&id)
    }
}

impl SettingsView {
    /// A dropdown over `titles`; `on_pick` gets the chosen position.
    pub fn dropdown(
        &mut self,
        id: WidgetId,
        titles: impl FnOnce() -> Vec<SharedString>,
        selected: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
        on_pick: impl Fn(&mut Self, usize, &mut Window, &mut Context<Self>) + 'static,
    ) -> Entity<Dropdown> {
        if let Some((entity, _)) = self.widgets.dropdowns.get(&id) {
            return entity.clone();
        }
        let items: Vec<Choice> = titles()
            .into_iter()
            .enumerate()
            .map(|(value, title)| Choice { title, value })
            .collect();
        let searchable = items.len() > 20;
        let entity = cx.new(|cx| {
            SelectState::new(items, selected.map(IndexPath::new), window, cx).searchable(searchable)
        });
        let subscription = cx.subscribe_in(
            &entity,
            window,
            move |this, _, event: &SelectEvent<Vec<Choice>>, window, cx| {
                let SelectEvent::Confirm(Some(value)) = event else {
                    return;
                };
                on_pick(this, *value, window, cx);
            },
        );
        self.widgets
            .dropdowns
            .insert(id, (entity.clone(), subscription));
        entity
    }

    /// A slider kept in step with `value` (another field may clamp it).
    pub fn slider(
        &mut self,
        id: WidgetId,
        range: (f32, f32, f32),
        value: f64,
        window: &mut Window,
        cx: &mut Context<Self>,
        on_change: impl Fn(&mut Self, f64, &mut Context<Self>) + 'static,
    ) -> Entity<SliderState> {
        let value = value as f32;
        if let Some((entity, _)) = self.widgets.sliders.get(&id) {
            let entity = entity.clone();
            if entity.read(cx).value() != SliderValue::Single(value) {
                entity.update(cx, |state, cx| state.set_value(value, window, cx));
            }
            return entity;
        }
        let (min, max, step) = range;
        let entity = cx.new(|_| {
            SliderState::new()
                .min(min)
                .max(max)
                .step(step)
                .default_value(value)
        });
        let subscription = cx.subscribe(&entity, move |this, _, event: &SliderEvent, cx| {
            let (SliderEvent::Change(value) | SliderEvent::Release(value)) = event;
            on_change(this, f64::from(value.end()), cx);
        });
        self.widgets
            .sliders
            .insert(id, (entity.clone(), subscription));
        entity
    }

    /// A text field. `value` only seeds it, so typing is never overwritten.
    pub fn input(
        &mut self,
        id: WidgetId,
        value: &str,
        placeholder: impl Into<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
        on_change: impl Fn(&mut Self, &str, &mut Context<Self>) + 'static,
    ) -> Entity<InputState> {
        if let Some((entity, _)) = self.widgets.inputs.get(&id) {
            return entity.clone();
        }
        let value = value.to_string();
        let placeholder = placeholder.into();
        let entity = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(value)
                .placeholder(placeholder)
        });
        let subscription = cx.subscribe(&entity, move |this, input, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                let value = input.read(cx).value();
                on_change(this, &value, cx);
            }
        });
        self.widgets
            .inputs
            .insert(id, (entity.clone(), subscription));
        entity
    }

    /// A text field for a number that something else (its slider) can also
    /// change. While it has the focus its text is left alone.
    pub fn number(
        &mut self,
        id: WidgetId,
        value: f64,
        window: &mut Window,
        cx: &mut Context<Self>,
        on_change: impl Fn(&mut Self, &str, &mut Context<Self>) + 'static,
    ) -> Entity<InputState> {
        let text = value.to_string();
        let entity = self.input(id, &text, "", window, cx, on_change);
        let (shown, focused) = {
            let state = entity.read(cx);
            (state.value(), state.focus_handle(cx).is_focused(window))
        };
        if !focused && !self.widgets.invalid.contains(&id) && shown.trim().parse() != Ok(value) {
            entity.update(cx, |state, cx| state.set_value(text, window, cx));
        }
        entity
    }
}

/// State of the "new app profile" panel.
pub struct NewProfileForm {
    pub recent: Vec<AppInfo>,
    pub name: Entity<InputState>,
    pub process: Entity<InputState>,
    pub class: Entity<InputState>,
    pub title: Entity<InputState>,
    pub focus: FocusHandle,
    /// Create was pressed with every match field empty.
    pub no_match: bool,
}

impl NewProfileForm {
    pub fn new(lang: Lang, window: &mut Window, cx: &mut App) -> Self {
        let mut field = |placeholder: &'static str| {
            cx.new(|cx| InputState::new(window, cx).placeholder(placeholder))
        };
        let name = field(lang.profile_name());
        let process = field(lang.process());
        let class = field(lang.window_class());
        let title = field(lang.title_contains());
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        Self {
            recent: Vec::new(),
            name,
            process,
            class,
            title,
            focus,
            no_match: false,
        }
    }
}
