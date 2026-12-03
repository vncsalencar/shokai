//! The filter bar over a table's rows: conditions of a column, a comparison
//! and a value, all of which apply, or a condition written in the engine's
//! own language. Enter applies; the table reloads with only matching rows.

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{ActiveTheme as _, Selectable as _, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::shortcut;
use crate::db::{DriverKind, Filter, FilterOp};
use crate::settings::ui_px;

pub enum FilterBarEvent {
    /// Load the rows that meet these.
    Apply {
        filters: Vec<Filter>,
        condition: Option<String>,
    },
    Close,
}

impl EventEmitter<FilterBarEvent> for FilterBar {}

struct Condition {
    column: String,
    op: FilterOp,
    value: Entity<InputState>,
}

pub struct FilterBar {
    kind: DriverKind,
    columns: Vec<String>,
    conditions: Vec<Condition>,
    /// Writing the condition by hand, instead of picking.
    raw: bool,
    raw_input: Entity<InputState>,
    /// What applies now, to tell the user when the bar differs from it.
    applied: (Vec<Filter>, Option<String>),
    _subscriptions: Vec<Subscription>,
}

impl FilterBar {
    pub fn new(kind: DriverKind, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let placeholder = match kind.info().sql {
            true => "A condition, as after WHERE: status = 'open' AND total > 100",
            false if kind == DriverKind::Redis => "A key pattern: user:*",
            false => "A filter document: { \"status\": \"open\" }",
        };
        let raw_input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        let subscription = cx.subscribe_in(&raw_input, window, |this, _, event, _, cx| {
            if let InputEvent::PressEnter { .. } = event {
                this.apply(cx);
            }
        });
        Self {
            kind,
            columns: Vec::new(),
            conditions: Vec::new(),
            raw: false,
            raw_input,
            applied: (Vec::new(), None),
            _subscriptions: vec![subscription],
        }
    }

    /// The table's columns, once its first page has them.
    pub fn set_columns(&mut self, columns: Vec<String>, cx: &mut Context<Self>) {
        self.columns = columns;
        cx.notify();
    }

    pub fn is_active(&self) -> bool {
        !self.applied.0.is_empty() || self.applied.1.is_some()
    }

    /// Adds a condition and focuses its value, or the first one when the bar
    /// opens empty.
    pub fn add(
        &mut self,
        column: Option<String>,
        op: FilterOp,
        value: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let column = column
            .or_else(|| self.columns.first().cloned())
            .unwrap_or_default();
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Value")
                .default_value(value.to_string())
        });
        self._subscriptions
            .push(cx.subscribe_in(&input, window, |this, _, event, _, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    this.apply(cx);
                }
            }));
        input.update(cx, |input, cx| input.focus(window, cx));
        self.raw = false;
        self.conditions.push(Condition {
            column,
            op,
            value: input,
        });
        cx.notify();
    }

    /// Opens with one empty condition, or focuses the first.
    pub fn open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.raw {
            self.raw_input
                .update(cx, |input, cx| input.focus(window, cx));
        } else if let Some(first) = self.conditions.first() {
            first.value.update(cx, |input, cx| input.focus(window, cx));
        } else {
            self.add(None, FilterOp::Contains, "", window, cx);
        }
    }

    /// Replaces the conditions with one and applies it: "filter by this
    /// value" from a cell, or a reference to another table's row.
    pub fn set_and_apply(
        &mut self,
        filters: Vec<Filter>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.conditions.clear();
        for filter in filters {
            self.add(Some(filter.column), filter.op, &filter.value, window, cx);
        }
        self.apply(cx);
    }

    fn filters(&self, cx: &App) -> Vec<Filter> {
        self.conditions
            .iter()
            .filter(|c| !c.column.is_empty())
            .filter_map(|c| {
                let value = c.value.read(cx).value().to_string();
                // A comparison without a value means nothing yet.
                if c.op.takes_value() && value.is_empty() && c.op != FilterOp::Eq {
                    return None;
                }
                Some(Filter {
                    column: c.column.clone(),
                    op: c.op,
                    value,
                })
            })
            .collect()
    }

    pub fn apply(&mut self, cx: &mut Context<Self>) {
        let (filters, condition) = if self.raw {
            let text = self.raw_input.read(cx).value().trim().to_string();
            (Vec::new(), (!text.is_empty()).then_some(text))
        } else {
            (self.filters(cx), None)
        };
        self.applied = (filters.clone(), condition.clone());
        cx.emit(FilterBarEvent::Apply { filters, condition });
        cx.notify();
    }

    fn clear(&mut self, cx: &mut Context<Self>) {
        self.conditions.clear();
        self.raw_input.update(cx, |_, cx| cx.notify());
        let was_active = self.is_active();
        self.applied = (Vec::new(), None);
        if was_active {
            cx.emit(FilterBarEvent::Apply {
                filters: Vec::new(),
                condition: None,
            });
        }
        cx.emit(FilterBarEvent::Close);
        cx.notify();
    }

    fn remove(&mut self, ix: usize, cx: &mut Context<Self>) {
        if ix < self.conditions.len() {
            self.conditions.remove(ix);
        }
        if self.conditions.is_empty() && !self.raw {
            self.clear(cx);
        } else {
            self.apply(cx);
        }
    }

    fn render_condition(&self, ix: usize, condition: &Condition, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme();
        let this = cx.weak_entity();
        let columns = self.columns.clone();
        let current_column = condition.column.clone();
        let column = Button::new(("column", ix))
            .outline()
            .xsmall()
            .child(
                h_flex()
                    .gap_1()
                    .child(if condition.column.is_empty() {
                        "Column".to_string()
                    } else {
                        condition.column.clone()
                    })
                    .child(component::Icon::new(assets::IconName::ChevronDown).xsmall()),
            )
            .dropdown_menu(move |menu, _, _| {
                columns.iter().fold(menu, |menu, name| {
                    let this = this.clone();
                    let name = name.clone();
                    menu.item(
                        PopupMenuItem::new(name.clone())
                            .checked(name == current_column)
                            .on_click(move |_, _, cx| {
                                this.update(cx, |bar, cx| {
                                    if let Some(c) = bar.conditions.get_mut(ix) {
                                        c.column = name.clone();
                                    }
                                    cx.notify();
                                })
                                .ok();
                            }),
                    )
                })
            });
        let this = cx.weak_entity();
        let current_op = condition.op;
        let op = Button::new(("op", ix))
            .outline()
            .xsmall()
            .child(
                h_flex()
                    .gap_1()
                    .child(condition.op.label())
                    .child(component::Icon::new(assets::IconName::ChevronDown).xsmall()),
            )
            .dropdown_menu(move |menu, _, _| {
                FilterOp::ALL.into_iter().fold(menu, |menu, op| {
                    let this = this.clone();
                    menu.item(
                        PopupMenuItem::new(op.label())
                            .checked(op == current_op)
                            .on_click(move |_, _, cx| {
                                this.update(cx, |bar, cx| {
                                    if let Some(c) = bar.conditions.get_mut(ix) {
                                        c.op = op;
                                    }
                                    cx.notify();
                                })
                                .ok();
                            }),
                    )
                })
            });
        h_flex()
            .gap_1p5()
            .child(
                div()
                    .w(ui_px(56.))
                    .whitespace_nowrap()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(if ix == 0 { "Where" } else { "and" }),
            )
            .child(column)
            .child(op)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .when(condition.op.takes_value(), |this| {
                        this.child(Input::new(&condition.value).xsmall().cleanable(true))
                    }),
            )
            .child(
                Button::new(("remove", ix))
                    .ghost()
                    .xsmall()
                    .icon(assets::IconName::X)
                    .tooltip("Remove this condition")
                    .on_click(cx.listener(move |this, _, _, cx| this.remove(ix, cx))),
            )
    }
}

impl Render for FilterBar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let rows: Vec<Div> = if self.raw {
            Vec::new()
        } else {
            self.conditions
                .iter()
                .enumerate()
                .map(|(ix, condition)| self.render_condition(ix, condition, cx))
                .collect()
        };
        let theme = cx.theme();
        let raw_label = if self.kind.info().sql { "SQL" } else { "Raw" };
        v_flex()
            .px_3()
            .py_2()
            .gap_1p5()
            .border_b_1()
            .border_color(theme.border)
            .bg(theme.muted.opacity(0.35))
            .key_context("FilterBar")
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" {
                    this.clear(cx);
                    cx.stop_propagation();
                }
            }))
            .children(rows)
            .when(self.raw, |this| {
                this.child(
                    h_flex()
                        .gap_1p5()
                        .child(
                            div()
                                .w(ui_px(56.))
                                .whitespace_nowrap()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child("Where"),
                        )
                        .child(
                            div()
                                .flex_1()
                                .child(Input::new(&self.raw_input).xsmall().cleanable(true)),
                        ),
                )
            })
            .child(
                h_flex()
                    .gap_1()
                    .pl(ui_px(62.))
                    .when(!self.raw, |this| {
                        this.child(
                            Button::new("add-condition")
                                .ghost()
                                .xsmall()
                                .icon(assets::IconName::Plus)
                                .label("Condition")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.add(None, FilterOp::Contains, "", window, cx)
                                })),
                        )
                    })
                    .child(
                        Button::new("raw")
                            .ghost()
                            .xsmall()
                            .label(raw_label)
                            .selected(self.raw)
                            .tooltip("Write the condition in the engine's own language")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.raw = !this.raw;
                                if this.raw {
                                    this.raw_input
                                        .update(cx, |input, cx| input.focus(window, cx));
                                }
                                cx.notify();
                            })),
                    )
                    .child(div().flex_1())
                    .child(
                        Button::new("clear-filters")
                            .ghost()
                            .xsmall()
                            .label("Clear")
                            .on_click(cx.listener(|this, _, _, cx| this.clear(cx))),
                    )
                    .child(
                        Button::new("apply-filters")
                            .primary()
                            .xsmall()
                            .label("Apply  ↵")
                            .on_click(cx.listener(|this, _, _, cx| this.apply(cx))),
                    ),
            )
            .child(
                div()
                    .pl(ui_px(62.))
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(format!("{} filters · Esc clears", shortcut("F"))),
            )
    }
}
