//! A table's columns, indexes and foreign keys.

use gpui_kit::component::{ActiveTheme as _, StyledExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::db::TableStructure;
use crate::settings::ui_px;

pub fn render_structure(structure: &TableStructure, cx: &App) -> impl IntoElement {
    let columns = section(
        "COLUMNS",
        structure.columns.len(),
        &["Name", "Type", "Nullable", "Default"],
        structure.columns.iter().map(|column| {
            vec![
                h_flex()
                    .gap_2()
                    .child(column.name.clone())
                    .when(column.primary_key, |this| this.child(badge("PK", cx)))
                    .into_any_element(),
                muted(&column.data_type, cx),
                muted(if column.nullable { "YES" } else { "NO" }, cx),
                match &column.default {
                    Some(default) => muted(default, cx),
                    None => null(cx),
                },
            ]
        }),
        cx,
    );
    let indexes = section(
        "INDEXES",
        structure.indexes.len(),
        &["Name", "Columns", "Kind"],
        structure.indexes.iter().map(|index| {
            let kind = if index.primary {
                "PRIMARY KEY"
            } else if index.unique {
                "UNIQUE"
            } else {
                "INDEX"
            };
            vec![
                div().child(index.name.clone()).into_any_element(),
                muted(&index.columns.join(", "), cx),
                muted(kind, cx),
            ]
        }),
        cx,
    );
    let foreign_keys = (!structure.foreign_keys.is_empty()).then(|| {
        section(
            "FOREIGN KEYS",
            structure.foreign_keys.len(),
            &["Name", "Columns", "References"],
            structure.foreign_keys.iter().map(|key| {
                let target = key.target().display_name();
                vec![
                    div().child(key.name.clone()).into_any_element(),
                    muted(&key.columns.join(", "), cx),
                    muted(&format!("{target} ({})", key.ref_columns.join(", ")), cx),
                ]
            }),
            cx,
        )
    });
    v_flex()
        .id("structure")
        .size_full()
        .overflow_y_scroll()
        .p_4()
        .gap_6()
        .child(columns)
        .child(indexes)
        .children(foreign_keys)
}

/// A titled grid laid out column by column, so each column is as wide as
/// its widest value and nothing is cut off; every cell has the same height,
/// which keeps the rows lined up. Wider than the view, it scrolls sideways.
fn section(
    title: &'static str,
    count: usize,
    headers: &[&'static str],
    rows: impl Iterator<Item = Vec<AnyElement>>,
    cx: &App,
) -> impl IntoElement {
    let theme = cx.theme();
    let mut columns: Vec<Vec<AnyElement>> = headers.iter().map(|_| Vec::new()).collect();
    for row in rows {
        for (column, cell) in columns.iter_mut().zip(row) {
            column.push(cell);
        }
    }
    let last = headers.len().saturating_sub(1);
    let cell = || {
        h_flex()
            .h(ui_px(30.))
            .px_3()
            .whitespace_nowrap()
            .border_b_1()
            .border_color(theme.table_row_border)
    };
    // As wide as its columns need, and at least as wide as the box.
    let grid = h_flex()
        .flex_shrink_0()
        .min_w_full()
        .items_start()
        .children(
            headers
                .iter()
                .zip(columns)
                .enumerate()
                .map(|(ix, (header, cells))| {
                    v_flex()
                        .map(|this| {
                            if ix == last {
                                this.flex_grow(1.)
                            } else {
                                this.flex_shrink_0()
                            }
                        })
                        .child(
                            cell()
                                .bg(theme.table_head)
                                .text_color(theme.table_head_foreground)
                                .font_medium()
                                .child(*header),
                        )
                        .children(cells.into_iter().map(|content| cell().child(content)))
                }),
        );
    v_flex()
        .gap_2()
        .child(
            div()
                .text_xs()
                .font_semibold()
                .text_color(theme.muted_foreground)
                .child(format!("{title}  {count}")),
        )
        .child(
            h_flex()
                .id(title)
                .rounded(theme.radius)
                .border_1()
                .border_color(theme.border)
                .overflow_x_scroll()
                .text_sm()
                .child(grid),
        )
}

fn muted(text: &str, cx: &App) -> AnyElement {
    div()
        .font_family(cx.theme().mono_font_family.clone())
        .text_color(cx.theme().muted_foreground)
        .child(text.to_string())
        .into_any_element()
}

fn null(cx: &App) -> AnyElement {
    div()
        .italic()
        .text_color(cx.theme().muted_foreground.opacity(0.6))
        .child("—")
        .into_any_element()
}

fn badge(text: &'static str, cx: &App) -> impl IntoElement {
    div()
        .px_1()
        .rounded(px(3.))
        .text_xs()
        .font_semibold()
        .bg(cx.theme().warning.opacity(0.2))
        .text_color(cx.theme().warning)
        .child(text)
}
