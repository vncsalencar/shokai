//! A searchable list of saved connections, for adding one to the window.

use std::rc::Rc;

use gpui_kit::component::command::{Command, CommandGroup, CommandItem, CommandState};
use gpui_kit::component::{ActiveTheme as _, IndexPath, StyledExt as _, WindowExt as _, h_flex};
use gpui_kit::*;

use crate::connections::{SavedConnection, driver_color, tag_color};

/// Opens the list; `picked` runs with the connection chosen.
pub fn open(
    candidates: Vec<SavedConnection>,
    window: &mut Window,
    cx: &mut App,
    picked: impl Fn(SavedConnection, &mut Window, &mut App) + 'static,
) {
    let candidates = Rc::new(candidates);
    let picked = Rc::new(picked);
    let state = cx.new(|cx| CommandState::new(window, cx));
    let focus_state = state.clone();
    window.open_dialog(cx, move |dialog, _, _| {
        let state = state.clone();
        let candidates = candidates.clone();
        let picked = picked.clone();
        dialog
            .title("Add a connection")
            .w(px(520.))
            .content(move |content, _, _| {
                let on_confirm = {
                    let candidates = candidates.clone();
                    let picked = picked.clone();
                    move |index: IndexPath, window: &mut Window, cx: &mut App| {
                        window.close_dialog(cx);
                        if let Some(saved) = candidates.get(index.row) {
                            picked(saved.clone(), window, cx);
                        }
                    }
                };
                content.child(
                    Command::new(&state)
                        .placeholder("Search saved connections…")
                        .group(CommandGroup::new().label("Saved connections").items(
                            candidates.iter().map(|saved| {
                                let (name, summary, tag, kind) =
                                    (saved.name.clone(), saved.summary(), saved.tag, saved.kind());
                                CommandItem::new()
                                    .label(saved.name.clone())
                                    .keywords([saved.summary(), kind.label().to_string()])
                                    .child(move |_, cx| {
                                        let theme = cx.theme();
                                        h_flex()
                                            .gap_2()
                                            .child(
                                                div()
                                                    .size_2()
                                                    .flex_shrink_0()
                                                    .rounded_full()
                                                    .bg(tag_color(tag)
                                                        .unwrap_or_else(|| driver_color(kind, cx))),
                                            )
                                            .child(div().font_medium().child(name.clone()))
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(theme.muted_foreground)
                                                    .child(format!(
                                                        "{}  ·  {}",
                                                        kind.label(),
                                                        summary
                                                    )),
                                            )
                                    })
                            }),
                        ))
                        .on_confirm(on_confirm)
                        .on_cancel(|window, cx| window.close_dialog(cx)),
                )
            })
    });
    // The search field takes focus once the dialog is up, so typing filters.
    let handle = window.window_handle();
    cx.defer(move |cx| {
        handle
            .update(cx, |_, window, cx| {
                focus_state.update(cx, |state, cx| state.focus(window, cx));
            })
            .ok();
    });
}

/// Opens a searchable list of names, such as a server's databases; `picked`
/// runs with the one chosen.
pub fn open_names(
    title: &'static str,
    placeholder: &'static str,
    names: Vec<String>,
    window: &mut Window,
    cx: &mut App,
    picked: impl Fn(String, &mut Window, &mut App) + 'static,
) {
    let names = Rc::new(names);
    let picked = Rc::new(picked);
    let state = cx.new(|cx| CommandState::new(window, cx));
    let focus_state = state.clone();
    window.open_dialog(cx, move |dialog, _, _| {
        let state = state.clone();
        let names = names.clone();
        let picked = picked.clone();
        dialog
            .title(title)
            .w(px(640.))
            .content(move |content, _, _| {
                let on_confirm = {
                    let names = names.clone();
                    let picked = picked.clone();
                    move |index: IndexPath, window: &mut Window, cx: &mut App| {
                        window.close_dialog(cx);
                        if let Some(name) = names.get(index.row) {
                            picked(name.clone(), window, cx);
                        }
                    }
                };
                content.child(
                    Command::new(&state)
                        .placeholder(placeholder)
                        .group(
                            CommandGroup::new().items(
                                names
                                    .iter()
                                    .map(|name| CommandItem::new().label(name.clone())),
                            ),
                        )
                        .on_confirm(on_confirm)
                        .on_cancel(|window, cx| window.close_dialog(cx)),
                )
            })
    });
    let handle = window.window_handle();
    cx.defer(move |cx| {
        handle
            .update(cx, |_, window, cx| {
                focus_state.update(cx, |state, cx| state.focus(window, cx));
            })
            .ok();
    });
}
