//! The saved connections, as a searchable list down the left.

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::Input;
use gpui_kit::component::{
    ActiveTheme as _, Icon, IconName, Selectable as _, Sizable as _, StyledExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::form::{driver_color, driver_short, tag_color};
use super::{ConnectionsView, Selection};
use crate::settings::ui_px;

impl ConnectionsView {
    pub(super) fn render_list(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let visible = self.visible(cx);
        let total = self.store.connections().len();
        let selected_new = self.selection == Selection::New;

        let theme = cx.theme();
        let items: Vec<AnyElement> = visible
            .iter()
            .map(|saved| {
                let id = saved.id.clone();
                let selected = self.selection == Selection::Saved(id.clone());
                let kind = saved.kind();
                h_flex()
                    .id(SharedString::from(format!("saved-{id}")))
                    .mx_2()
                    .px_2()
                    .py_1p5()
                    .gap_2p5()
                    .rounded(theme.radius)
                    .cursor_pointer()
                    .when(selected, |this| {
                        this.bg(theme.sidebar_accent)
                            .text_color(theme.sidebar_accent_foreground)
                    })
                    .when(!selected, |this| {
                        this.hover(|this| this.bg(theme.sidebar_accent.opacity(0.5)))
                    })
                    .child(
                        div()
                            .w(px(3.))
                            .h(ui_px(28.))
                            .rounded_full()
                            .bg(tag_color(saved.tag).unwrap_or(theme.transparent)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_shrink_0()
                            .items_center()
                            .justify_center()
                            .size(px(26.))
                            .rounded(theme.radius)
                            .bg(driver_color(kind, cx).opacity(0.15))
                            .text_color(driver_color(kind, cx))
                            .text_xs()
                            .font_semibold()
                            .child(driver_short(kind)),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .text_sm()
                                    .font_medium()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .whitespace_nowrap()
                                    .child(saved.name.clone()),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .whitespace_nowrap()
                                    .child(saved.summary()),
                            ),
                    )
                    .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                        this.list_focus.focus(window, cx);
                        this.select(id.clone(), window, cx);
                        if event.click_count() >= 2 {
                            this.connect(window, cx);
                        }
                    }))
                    .into_any_element()
            })
            .collect();

        let projects = self.render_project_rows(cx);
        let project_total = self.store.projects().len();
        let theme = cx.theme();
        let selected_new_project = self.selection == Selection::NewProject;
        let heading = |label: String, button: Button| {
            h_flex()
                .px_3()
                .pt_3()
                .pb_1()
                .justify_between()
                .child(
                    div()
                        .text_xs()
                        .font_semibold()
                        .text_color(theme.muted_foreground)
                        .child(label),
                )
                .child(button)
        };

        v_flex()
            .w(px(300.))
            .h_full()
            .flex_shrink_0()
            .bg(theme.sidebar)
            .border_r_1()
            .border_color(theme.sidebar_border)
            .child(
                div().px_3().pt_3().child(
                    Input::new(&self.search)
                        .small()
                        .prefix(Icon::new(IconName::Search).small())
                        .cleanable(true),
                ),
            )
            .child(
                v_flex()
                    .id("saved-connections")
                    .track_focus(&self.list_focus)
                    .on_key_down(cx.listener(Self::on_list_key))
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .gap_0p5()
                    .pb_2()
                    .child(heading(
                        format!("PROJECTS  {project_total}"),
                        Button::new("new-project")
                            .ghost()
                            .xsmall()
                            .icon(IconName::Plus)
                            .label("New")
                            .tooltip("Group connections to open them together")
                            .selected(selected_new_project)
                            .on_click(
                                cx.listener(|this, _, window, cx| this.new_project(window, cx)),
                            ),
                    ))
                    .children(projects)
                    .when(project_total == 0, |this| {
                        this.child(
                            div()
                                .px_4()
                                .pb_1()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child("Group connections to open them together in one window."),
                        )
                    })
                    .child(heading(
                        format!("CONNECTIONS  {total}"),
                        Button::new("new-connection")
                            .ghost()
                            .xsmall()
                            .icon(IconName::Plus)
                            .label("New")
                            .selected(selected_new)
                            .on_click(
                                cx.listener(|this, _, window, cx| this.new_connection(window, cx)),
                            ),
                    ))
                    .children(items)
                    .when(visible.is_empty(), |this| {
                        this.child(
                            div()
                                .px_4()
                                .py_2()
                                .text_sm()
                                .text_color(theme.muted_foreground)
                                .child(if total == 0 {
                                    "No saved connections yet. Fill in the form to add one."
                                } else {
                                    "No connections match."
                                }),
                        )
                    }),
            )
    }
}
