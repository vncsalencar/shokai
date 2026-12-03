//! Projects on the connections screen: their rows in the list, and the form
//! that names one and picks its connections.

use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::Input;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Sizable as _, StyledExt as _, WindowExt as _, h_flex,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::form::{driver_color, driver_short, tag_color};
use super::store::{Project, SavedConnection};
use super::{ConnectionsEvent, ConnectionsView, Selection, set_text};
use crate::settings::ui_px;

impl ConnectionsView {
    fn project(&self) -> Option<&Project> {
        match &self.selection {
            Selection::Project(id) => self.store.project(id),
            _ => None,
        }
    }

    /// The projects that match the search: by name, or by a connection's.
    pub(super) fn visible_projects(&self, cx: &App) -> Vec<&Project> {
        let needle = self.search.read(cx).value().to_lowercase();
        self.store
            .projects()
            .into_iter()
            .filter(|project| {
                needle.is_empty()
                    || project.name.to_lowercase().contains(&needle)
                    || self
                        .store
                        .project_connections(project)
                        .iter()
                        .any(|c| c.name.to_lowercase().contains(&needle))
            })
            .collect()
    }

    pub(super) fn new_project(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.selection = Selection::NewProject;
        set_text(&self.project_name, "", window, cx);
        // A connection selected a moment ago is the likely first member.
        self.project_members = Vec::new();
        self.reset_feedback();
        self.project_name
            .update(cx, |input, cx| input.focus(window, cx));
        cx.notify();
    }

    pub(super) fn select_project(
        &mut self,
        id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(project) = self.store.project(&id).cloned() else {
            return;
        };
        self.selection = Selection::Project(id);
        set_text(&self.project_name, project.name.clone(), window, cx);
        // Members that were deleted since drop out here.
        self.project_members = self
            .store
            .project_connections(&project)
            .into_iter()
            .map(|c| c.id)
            .collect();
        self.reset_feedback();
        cx.notify();
    }

    fn toggle_member(&mut self, id: &str, checked: bool, cx: &mut Context<Self>) {
        self.project_members.retain(|m| m != id);
        if checked {
            self.project_members.push(id.to_string());
        }
        cx.notify();
    }

    /// Saves the form as a project, new or not. `None` when it can't be.
    fn save_project(&mut self, cx: &mut Context<Self>) -> Option<Project> {
        let name = self.project_name.read(cx).value().trim().to_string();
        if name.is_empty() {
            self.error = Some("Give the project a name.".into());
            cx.notify();
            return None;
        }
        if self.project_members.is_empty() {
            self.error = Some("Pick at least one connection for the project.".into());
            cx.notify();
            return None;
        }
        let project = match self.project() {
            Some(existing) => Project {
                name,
                connections: self.project_members.clone(),
                ..existing.clone()
            },
            None => Project::new(name, self.project_members.clone()),
        };
        if let Err(error) = self.store.upsert_project(project.clone()) {
            self.error = Some(format!("Couldn't save: {error:#}").into());
            cx.notify();
            return None;
        }
        self.selection = Selection::Project(project.id.clone());
        self.error = None;
        cx.notify();
        Some(project)
    }

    pub(super) fn open_project(&mut self, cx: &mut Context<Self>) {
        if let Some(project) = self.save_project(cx) {
            cx.emit(ConnectionsEvent::OpenProject(project));
        }
    }

    fn confirm_delete_project(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(project) = self.project().cloned() else {
            return;
        };
        let view = cx.entity().downgrade();
        window.open_alert_dialog(cx, move |dialog, _, _| {
            let view = view.clone();
            let id = project.id.clone();
            dialog
                .title(format!("Delete “{}”?", project.name))
                .description(
                    "This removes the project and its saved tabs. Its connections stay saved.",
                )
                .ok_text("Delete")
                .ok_variant(ButtonVariant::Danger)
                .show_cancel(true)
                .on_ok(move |_, window, cx| {
                    view.update(cx, |this, cx| {
                        if let Err(error) = this.store.remove_project(&id) {
                            this.error = Some(format!("Couldn't delete: {error:#}").into());
                            cx.notify();
                            return;
                        }
                        this.new_project(window, cx);
                    })
                    .ok();
                    true
                })
        });
    }

    /// The project rows in the list.
    pub(super) fn render_project_rows(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let theme = cx.theme();
        self.visible_projects(cx)
            .into_iter()
            .map(|project| {
                let id = project.id.clone();
                let selected = self.selection == Selection::Project(id.clone());
                let members = self.store.project_connections(project);
                let summary = match members.len() {
                    0 => "No connections".to_string(),
                    n => format!(
                        "{n} connection{} · {}",
                        if n == 1 { "" } else { "s" },
                        members
                            .iter()
                            .map(|m| m.name.as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    ),
                };
                h_flex()
                    .id(SharedString::from(format!("project-{id}")))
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
                    // The members' colours, stacked like the connections' badges.
                    .child(
                        div()
                            .flex()
                            .flex_shrink_0()
                            .items_center()
                            .justify_center()
                            .size(px(26.))
                            .rounded(theme.radius)
                            .bg(theme.muted)
                            .child(h_flex().gap_0p5().children(members.iter().take(3).map(|m| {
                                div()
                                    .size_1p5()
                                    .rounded_full()
                                    .bg(tag_color(m.tag)
                                        .unwrap_or_else(|| driver_color(m.kind(), cx)))
                            }))),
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
                                    .child(project.name.clone()),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .whitespace_nowrap()
                                    .child(summary),
                            ),
                    )
                    .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                        this.select_project(id.clone(), window, cx);
                        if event.click_count() >= 2 {
                            this.open_project(cx);
                        }
                    }))
                    .into_any_element()
            })
            .collect()
    }

    /// One saved connection in the project form, with its checkbox.
    fn render_member(&self, saved: &SavedConnection, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let id = saved.id.clone();
        let checked = self.project_members.contains(&saved.id);
        let kind = saved.kind();
        h_flex()
            .id(SharedString::from(format!("member-{id}")))
            .gap_2p5()
            .px_3()
            .h(ui_px(40.))
            .border_b_1()
            .border_color(theme.border)
            .cursor_pointer()
            .hover(|this| this.bg(theme.muted.opacity(0.5)))
            .child(Checkbox::new(SharedString::from(format!("member-check-{id}"))).checked(checked))
            .child(
                div()
                    .w(px(3.))
                    .h(ui_px(22.))
                    .rounded_full()
                    .bg(tag_color(saved.tag).unwrap_or(theme.transparent)),
            )
            .child(
                div()
                    .flex()
                    .flex_shrink_0()
                    .items_center()
                    .justify_center()
                    .size(px(22.))
                    .rounded(theme.radius)
                    .bg(driver_color(kind, cx).opacity(0.15))
                    .text_color(driver_color(kind, cx))
                    .text_xs()
                    .font_semibold()
                    .child(driver_short(kind)),
            )
            .child(div().text_sm().font_medium().child(saved.name.clone()))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(saved.summary()),
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                this.toggle_member(&id, !checked, cx);
            }))
    }

    pub(super) fn render_project_form(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let existing = self.project().is_some();
        let title: SharedString = self
            .project()
            .map(|p| p.name.clone().into())
            .unwrap_or_else(|| "New project".into());
        let connections: Vec<SavedConnection> =
            self.store.connections().into_iter().cloned().collect();
        let count = self.project_members.len();
        let members = connections
            .iter()
            .map(|saved| self.render_member(saved, cx).into_any_element())
            .collect::<Vec<_>>();
        let theme = cx.theme();
        let label = |text: &'static str| {
            div()
                .text_xs()
                .font_medium()
                .text_color(theme.muted_foreground)
                .child(text)
        };

        let footer = h_flex()
            .gap_2()
            .when(existing, |this| {
                this.child(
                    Button::new("delete-project")
                        .ghost()
                        .small()
                        .icon(assets::IconName::Trash)
                        .tooltip("Delete the project")
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.confirm_delete_project(window, cx)
                        })),
                )
            })
            .child(div().flex_1())
            .child(
                Button::new("save-project")
                    .label("Save")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.save_project(cx);
                    })),
            )
            .child(
                Button::new("open-project")
                    .primary()
                    .label("Open")
                    .disabled(count == 0)
                    .on_click(cx.listener(|this, _, _, cx| this.open_project(cx))),
            );

        v_flex()
            .flex_1()
            .h_full()
            .min_w_0()
            .child(
                div()
                    .id("project-form")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(
                        v_flex().items_center().pt_6().pb_4().px_8().child(
                            v_flex()
                                .w_full()
                                .max_w(px(560.))
                                .gap_4()
                                .child(div().text_xl().font_semibold().child(title))
                                .child(
                                    div()
                                        .text_sm()
                                        .text_color(theme.muted_foreground)
                                        .child(
                                            "A project opens several connections in one window. \
                                             Each connects on its own, every tab remembers which \
                                             one it uses, and the tabs and layout are kept with \
                                             the project.",
                                        ),
                                )
                                .child(
                                    v_flex()
                                        .gap_1p5()
                                        .child(label("Name"))
                                        .child(Input::new(&self.project_name)),
                                )
                                .child(
                                    v_flex()
                                        .gap_1p5()
                                        .child(
                                            h_flex()
                                                .justify_between()
                                                .child(label("Connections"))
                                                .child(
                                                    div()
                                                        .text_xs()
                                                        .text_color(theme.muted_foreground)
                                                        .child(format!("{count} selected")),
                                                ),
                                        )
                                        .child(
                                            v_flex()
                                                .rounded(theme.radius)
                                                .border_1()
                                                .border_color(theme.border)
                                                .overflow_hidden()
                                                .children(members)
                                                .when(connections.is_empty(), |this| {
                                                    this.child(
                                                        div()
                                                            .p_3()
                                                            .text_sm()
                                                            .text_color(theme.muted_foreground)
                                                            .child(
                                                                "No saved connections yet. Add one first, then group it here.",
                                                            ),
                                                    )
                                                }),
                                        ),
                                ),
                        ),
                    ),
            )
            .child(
                v_flex()
                    .items_center()
                    .px_8()
                    .py_3()
                    .border_t_1()
                    .border_color(theme.border)
                    .bg(theme.background)
                    .child(
                        v_flex()
                            .w_full()
                            .max_w(px(560.))
                            .gap_3()
                            .when_some(self.error.clone(), |this, error| {
                                this.child(
                                    div()
                                        .text_sm()
                                        .text_color(theme.danger)
                                        .child(error),
                                )
                            })
                            .child(footer),
                    ),
            )
    }
}
