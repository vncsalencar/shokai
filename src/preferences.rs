//! The Preferences window, and the shortcuts that change settings directly.
//! It is a window of its own rather than a dialog, so a change shows in the
//! main window as it is made.

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::setting::{
    NumberFieldOptions, SettingField, SettingGroup, SettingItem, SettingPage,
    Settings as SettingsView,
};
use gpui_kit::component::{ActiveTheme as _, Sizable as _, ThemeRegistry, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::settings::{Appearance, EditorKeys, ResultLimits, Settings, ThemePreference};
use crate::workspace::shortcut;

actions!(
    preferences,
    [
        OpenPreferences,
        ZoomIn,
        ZoomOut,
        ZoomReset,
        InstallCommandLine
    ]
);

pub fn init(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("cmd-,", OpenPreferences, None),
        KeyBinding::new("ctrl-,", OpenPreferences, None),
        KeyBinding::new("cmd-=", ZoomIn, None),
        KeyBinding::new("cmd-+", ZoomIn, None),
        KeyBinding::new("ctrl-=", ZoomIn, None),
        KeyBinding::new("ctrl-+", ZoomIn, None),
        KeyBinding::new("cmd--", ZoomOut, None),
        KeyBinding::new("ctrl--", ZoomOut, None),
        KeyBinding::new("cmd-0", ZoomReset, None),
        KeyBinding::new("ctrl-0", ZoomReset, None),
    ]);
    cx.on_action(|_: &InstallCommandLine, cx| command_line(false, cx));
}

/// Steps the UI scale by 10%, within 50% to 250%.
pub fn zoom(step: f32, cx: &mut App) {
    Settings::update(cx, |settings| {
        let scale = &mut settings.appearance.ui_scale;
        *scale = if step == 0. {
            1.0
        } else {
            ((*scale + step) * 10.).round() / 10.
        }
        .clamp(0.5, 2.5);
    });
}

/// Every font the system knows, listed once.
struct FontList(Vec<SharedString>);

impl Global for FontList {}

fn fonts(cx: &mut App) -> Vec<SharedString> {
    if !cx.has_global::<FontList>() {
        let mut names = cx.text_system().all_font_names();
        names.sort_by_key(|name| name.to_lowercase());
        names.dedup();
        cx.set_global(FontList(names.into_iter().map(Into::into).collect()));
    }
    cx.global::<FontList>().0.clone()
}

/// The open Preferences window, so a second request brings it forward.
struct PreferencesWindow(Option<AnyWindowHandle>);

impl Global for PreferencesWindow {}

pub fn open(_: &mut Window, cx: &mut App) {
    if let Some(handle) = cx.try_global::<PreferencesWindow>().and_then(|w| w.0)
        && handle
            .update(cx, |_, window, _| window.activate_window())
            .is_ok()
    {
        return;
    }
    // Listing fonts can take a moment the first time; do it before the
    // window is on screen rather than during its first frame.
    let _ = fonts(cx);
    check_command_line(cx);
    let bounds = Bounds::centered(None, size(px(920.), px(680.)), cx);
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        window_min_size: Some(size(px(680.), px(460.))),
        titlebar: Some(TitlebarOptions {
            title: Some("Preferences".into()),
            ..Default::default()
        }),
        ..Default::default()
    };
    let opened = gpui_kit::open_window(options, cx, |window, cx| {
        window.on_window_should_close(cx, |_, cx| {
            cx.set_global(PreferencesWindow(None));
            true
        });
        cx.new(|_| PreferencesView)
    });
    match opened {
        Ok((handle, _)) => cx.set_global(PreferencesWindow(Some(handle))),
        Err(error) => tracing::warn!(%error, "couldn't open the preferences window"),
    }
}

struct PreferencesView;

impl Render for PreferencesView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let pages = [
            theme_page(cx),
            text_page(cx),
            query_page(),
            keyboard_page(),
            command_line_page(),
        ];
        let theme = cx.theme();
        let settings_file = crate::paths::config_dir().map(|dir| dir.join("settings.json"));
        let themes_dir = crate::themes::user_dir();
        v_flex()
            .size_full()
            .bg(theme.background)
            .text_color(theme.foreground)
            .line_height(relative(Settings::appearance(cx).ui_line_height()))
            .child(
                div().flex_1().min_h_0().child(
                    SettingsView::new("preferences")
                        .sidebar_width(px(180.))
                        .pages(pages),
                ),
            )
            .child(
                h_flex()
                    .px_4()
                    .py_2()
                    .gap_2()
                    .border_t_1()
                    .border_color(theme.border)
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(
                        div()
                            .flex_1()
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .child(
                                settings_file
                                    .as_ref()
                                    .map(|path| format!("Saved to {}", path.display()))
                                    .unwrap_or_else(|| {
                                        "No config directory; settings won't be saved.".into()
                                    }),
                            ),
                    )
                    .when_some(settings_file, |this, path| {
                        this.child(
                            Button::new("open-settings")
                                .ghost()
                                .xsmall()
                                .label("Open settings.json")
                                .on_click(move |_, _, cx| cx.open_with_system(&path)),
                        )
                    })
                    .when_some(themes_dir, |this, dir| {
                        this.child(
                            Button::new("open-themes")
                                .ghost()
                                .xsmall()
                                .label("Themes folder")
                                .on_click(move |_, _, cx| cx.open_with_system(&dir)),
                        )
                    })
                    .child(
                        Button::new("reset-all")
                            .ghost()
                            .xsmall()
                            .label("Reset everything")
                            .on_click(|_, _, cx| {
                                Settings::update(cx, |s| s.appearance = Appearance::default())
                            }),
                    ),
            )
    }
}

fn keyboard_page() -> SettingPage {
    let rows: Vec<(String, &'static str)> = vec![
        (shortcut("P"), "Go to an open tab, a table or a command"),
        (shortcut("T"), "New query tab"),
        (shortcut("O"), "Open .sql files"),
        (shortcut("Y"), "Search the query history"),
        (shortcut("F"), "Filter a table's rows"),
        (shortcut("W"), "Close the tab"),
        (
            if cfg!(target_os = "macos") {
                "⌃Tab / ⌃⇧Tab, ⌘⇧] / ⌘⇧[".into()
            } else {
                "Ctrl+Tab / Ctrl+Shift+Tab".into()
            },
            "Next / previous tab",
        ),
        (shortcut("⇧N"), "Open the notebook"),
        (shortcut("B"), "Show or hide the tables"),
        (shortcut("R"), "Reload the tables"),
        (
            shortcut("↵"),
            "Run the query, or the selection; in a notebook, the focused cell in place",
        ),
        (
            "⇧↵ / ⌥↵".into(),
            "In a notebook: run the cell and move on / run it and insert a cell below",
        ),
        (shortcut("⌥N"), "New notebook"),
        (
            shortcut("S"),
            "Commit pending edits; in a query tab, save its file",
        ),
        (
            "Enter / Tab / Esc".into(),
            "Edit a cell / commit and move right / cancel",
        ),
        (shortcut(","), "Preferences"),
        (
            ":".into(),
            "With Vim or Helix keys: :w saves, :q closes the tab, :wq both, :run, :N, :s/old/new/g",
        ),
        (
            "Esc".into(),
            "Normal mode in an editor, with Vim or Helix keys on",
        ),
        (
            format!("{}  {}  {}", shortcut("+"), shortcut("−"), shortcut("0")),
            "UI scale up, down, reset",
        ),
        (
            "Drag a tab".into(),
            "Reorder it, or drop it on an edge to split the view",
        ),
    ];
    SettingPage::new("Keyboard").group(
        SettingGroup::new()
            .title("Shortcuts")
            .description("Not configurable yet.")
            .items(rows.into_iter().map(|(keys, what)| {
                SettingItem::render(move |_, _, cx| {
                    h_flex()
                        .gap_4()
                        .py_1()
                        .text_sm()
                        .child(
                            div()
                                .w(px(150.))
                                .flex_shrink_0()
                                .font_family(cx.theme().mono_font_family.clone())
                                .child(keys.clone()),
                        )
                        .child(div().text_color(cx.theme().muted_foreground).child(what))
                })
            })),
    )
}

fn font_options(cx: &mut App, default_label: &str) -> Vec<(SharedString, SharedString)> {
    let mut options = vec![(
        SharedString::new_static(""),
        default_label.to_string().into(),
    )];
    options.extend(fonts(cx).into_iter().map(|name| (name.clone(), name)));
    options
}

fn number(min: f64, max: f64, step: f64) -> NumberFieldOptions {
    NumberFieldOptions { min, max, step }
}

/// An `f32` setting as the number field shows it, without the noise an
/// `f32` picks up on the way to `f64` (1.3 would otherwise read 1.2999).
fn shown(value: f32) -> f64 {
    (value as f64 * 100.).round() / 100.
}

fn theme_page(cx: &App) -> SettingPage {
    let registry = ThemeRegistry::global(cx);
    let themes = |dark: bool| -> Vec<(SharedString, SharedString)> {
        let mut options = vec![(SharedString::new_static(""), "Default".into())];
        options.extend(
            registry
                .sorted_themes()
                .into_iter()
                .filter(|theme| theme.mode.is_dark() == dark && !theme.is_default)
                .map(|theme| (theme.name.clone(), theme.name.clone())),
        );
        options
    };
    let folder = crate::themes::user_dir()
        .map(|dir| dir.display().to_string())
        .unwrap_or_else(|| "the config directory".into());

    SettingPage::new("Theme").group(
        SettingGroup::new()
            .title("Theme")
            .item(
                SettingItem::new(
                    "Appearance",
                    SettingField::dropdown(
                        ThemePreference::ALL
                            .into_iter()
                            .map(|p| (p.key().into(), p.label().into()))
                            .collect(),
                        |cx| Settings::appearance(cx).theme_mode.key().into(),
                        |value, cx| {
                            Settings::update(cx, |s| {
                                s.appearance.theme_mode = ThemePreference::from_key(&value)
                            })
                        },
                    ),
                )
                .description("Which of the two themes below is in use."),
            )
            .item(SettingItem::new(
                "Light theme",
                SettingField::scrollable_dropdown(
                    themes(false),
                    |cx| Settings::appearance(cx).light_theme.clone().into(),
                    |value, cx| {
                        Settings::update(cx, |s| s.appearance.light_theme = value.to_string())
                    },
                ),
            ))
            .item(SettingItem::new(
                "Dark theme",
                SettingField::scrollable_dropdown(
                    themes(true),
                    |cx| Settings::appearance(cx).dark_theme.clone().into(),
                    |value, cx| {
                        Settings::update(cx, |s| s.appearance.dark_theme = value.to_string())
                    },
                ),
            ))
            .item(SettingItem::render(move |_, _, cx| {
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(format!(
                        "Your own themes go in {folder}. Files use the gpui-kit theme format and are picked up as soon as they change."
                    ))
            })),
    )
}

fn text_page(cx: &mut App) -> SettingPage {
    let ui_fonts = font_options(cx, "System default");
    let table_fonts = font_options(cx, "Default monospace");
    let editor_fonts = font_options(cx, "Default monospace");

    SettingPage::new("Text")
        .group(
            SettingGroup::new()
                .title("Interface")
                .item(
                    SettingItem::new(
                        "Scale",
                        SettingField::number_input(
                            number(50., 250., 10.),
                            |cx| (Settings::appearance(cx).ui_scale * 100.).round() as f64,
                            |value, cx| {
                                Settings::update(cx, |s| {
                                    s.appearance.ui_scale = value as f32 / 100.
                                })
                            },
                        )
                        .default_value(100.),
                    )
                    .description("Percent. Scales every text size at once; ⌘+ and ⌘− do the same."),
                )
                .item(SettingItem::new(
                    "Font",
                    SettingField::scrollable_dropdown(
                        ui_fonts,
                        |cx| Settings::appearance(cx).ui_font.clone().into(),
                        |value, cx| {
                            Settings::update(cx, |s| s.appearance.ui_font = value.to_string())
                        },
                    ),
                ))
                .item(
                    SettingItem::new(
                        "Base size",
                        SettingField::number_input(
                            number(10., 28., 1.),
                            |cx| shown(Settings::appearance(cx).ui_font_size),
                            |value, cx| {
                                Settings::update(cx, |s| s.appearance.ui_font_size = value as f32)
                            },
                        )
                        .default_value(16.),
                    )
                    .description("Most text is drawn at 87% of this."),
                )
                .item(
                    SettingItem::new(
                        "Line height",
                        SettingField::number_input(
                            number(1., 2., 0.1),
                            |cx| shown(Settings::appearance(cx).ui_line_height),
                            |value, cx| {
                                Settings::update(cx, |s| s.appearance.ui_line_height = value as f32)
                            },
                        )
                        .default_value(1.3),
                    )
                    .description("As a multiple of the font size."),
                ),
        )
        .group(
            SettingGroup::new()
                .title("Results and tables")
                .item(SettingItem::new(
                    "Font",
                    SettingField::scrollable_dropdown(
                        table_fonts,
                        |cx| Settings::appearance(cx).table_font.clone().into(),
                        |value, cx| {
                            Settings::update(cx, |s| s.appearance.table_font = value.to_string())
                        },
                    ),
                ))
                .item(SettingItem::new(
                    "Size",
                    SettingField::number_input(
                        number(8., 28., 1.),
                        |cx| shown(Settings::appearance(cx).table_font_size),
                        |value, cx| {
                            Settings::update(cx, |s| s.appearance.table_font_size = value as f32)
                        },
                    )
                    .default_value(13.),
                ))
                .item(
                    SettingItem::new(
                        "Row height",
                        SettingField::number_input(
                            number(1., 2.5, 0.1),
                            |cx| shown(Settings::appearance(cx).table_line_height),
                            |value, cx| {
                                Settings::update(cx, |s| {
                                    s.appearance.table_line_height = value as f32
                                })
                            },
                        )
                        .default_value(1.6),
                    )
                    .description(
                        "As a multiple of the font size. Rows snap to the nearest of four heights.",
                    ),
                ),
        )
        .group(
            SettingGroup::new()
                .title("SQL editor")
                .item(
                    SettingItem::new(
                        "Keys",
                        SettingField::dropdown(
                            EditorKeys::ALL
                                .into_iter()
                                .map(|k| (k.key().into(), k.label().into()))
                                .collect(),
                            |cx| Settings::appearance(cx).editor_keys.key().into(),
                            |value, cx| {
                                Settings::update(cx, |s| {
                                    s.appearance.editor_keys = EditorKeys::from_key(&value)
                                })
                            },
                        ),
                    )
                    .description(
                        "Vim and Helix start in normal mode and Esc leaves insert mode. Applies to query tabs and notebook cells.",
                    ),
                )
                .item(SettingItem::new(
                    "Font",
                    SettingField::scrollable_dropdown(
                        editor_fonts,
                        |cx| Settings::appearance(cx).editor_font.clone().into(),
                        |value, cx| {
                            Settings::update(cx, |s| s.appearance.editor_font = value.to_string())
                        },
                    ),
                ))
                .item(SettingItem::new(
                    "Size",
                    SettingField::number_input(
                        number(8., 32., 1.),
                        |cx| shown(Settings::appearance(cx).editor_font_size),
                        |value, cx| {
                            Settings::update(cx, |s| s.appearance.editor_font_size = value as f32)
                        },
                    )
                    .default_value(14.),
                ))
                .item(SettingItem::new(
                    "Line height",
                    SettingField::number_input(
                        number(1., 2.5, 0.1),
                        |cx| shown(Settings::appearance(cx).editor_line_height),
                        |value, cx| {
                            Settings::update(cx, |s| s.appearance.editor_line_height = value as f32)
                        },
                    )
                    .default_value(1.5),
                )),
        )
}

fn query_page() -> SettingPage {
    SettingPage::new("Queries")
        .group(
            SettingGroup::new()
                .title("Query results")
                .item(
                    SettingItem::new(
                        "Rows kept per result",
                        SettingField::number_input(
                            number(100., 10_000_000., 10_000.),
                            |cx| Settings::global(cx).results.max_rows as f64,
                            |value, cx| {
                                Settings::update(cx, |s| s.results.max_rows = value as u32)
                            },
                        )
                        .default_value(ResultLimits::default().max_rows as f64),
                    )
                    .description(
                        "A query can return any number of rows; past this many the rest aren't fetched, and the result says so.",
                    ),
                )
                .item(
                    SettingItem::new(
                        "Memory per result (MB)",
                        SettingField::number_input(
                            number(16., 4096., 16.),
                            |cx| Settings::global(cx).results.max_megabytes as f64,
                            |value, cx| {
                                Settings::update(cx, |s| s.results.max_megabytes = value as u32)
                            },
                        )
                        .default_value(ResultLimits::default().max_megabytes as f64),
                    )
                    .description(
                        "Rows of long values fill this before the row limit; a result stops here too.",
                    ),
                )
                .item(
                    SettingItem::new(
                        "Longest value shown (KB)",
                        SettingField::number_input(
                            number(1., 16_384., 16.),
                            |cx| Settings::global(cx).results.value_kilobytes as f64,
                            |value, cx| {
                                Settings::update(cx, |s| s.results.value_kilobytes = value as u32)
                            },
                        )
                        .default_value(ResultLimits::default().value_kilobytes as f64),
                    )
                    .description(
                        "Longer values are cut in the grid. In a table tab, copying or editing one fetches the whole value first.",
                    ),
                ),
        )
        .group(
            SettingGroup::new().title("Startup").item(
                SettingItem::new(
                    "Reopen the last project or connection",
                    SettingField::switch(
                        |cx| Settings::appearance(cx).reopen_on_launch,
                        |value, cx| {
                            Settings::update(cx, |s| s.appearance.reopen_on_launch = value)
                        },
                    ),
                )
                .description(
                    "What was open when the app quit opens again, connecting in the background. Closing it with Close project or Disconnect starts at the connections screen next time.",
                ),
            ),
        )
        .group(
        SettingGroup::new().title("Notebook").item(
            SettingItem::new(
                "Open the notebook when connecting",
                SettingField::switch(
                    |cx| Settings::appearance(cx).open_notebook_on_connect,
                    |value, cx| {
                        Settings::update(cx, |s| s.appearance.open_notebook_on_connect = value)
                    },
                ),
            )
            .description(
                "The notebook runs SQL in cells, keeps every result, and can diff a cell's runs. It is always one click away in the tab bar.",
            ),
        ),
    )
}

/// Whether the `shokai` command is on the path, as Preferences shows it.
#[derive(Default)]
struct CommandLine {
    /// Where it is installed; `None` until checked, which on Windows
    /// takes a moment.
    installed: Option<Option<std::path::PathBuf>>,
    busy: bool,
    /// What the last install or removal came to, and whether it failed.
    message: Option<(String, bool)>,
}

impl Global for CommandLine {}

fn update_command_line(cx: &mut App, f: impl FnOnce(&mut CommandLine)) {
    f(cx.default_global::<CommandLine>());
    cx.refresh_windows();
}

/// Checks where the command is installed, off the main thread.
fn check_command_line(cx: &mut App) {
    let task = cx
        .background_executor()
        .spawn(async { crate::cli::install::status() });
    cx.spawn(async move |cx| {
        let installed = task.await;
        cx.update(|cx| update_command_line(cx, |state| state.installed = Some(installed)));
    })
    .detach();
}

/// Installs the command, or removes it, then says how it went: on the
/// Preferences page, and as a notification in the window in front.
fn command_line(remove: bool, cx: &mut App) {
    if cx.default_global::<CommandLine>().busy {
        return;
    }
    update_command_line(cx, |state| state.busy = true);
    let task = cx.background_executor().spawn(async move {
        use crate::cli::install;
        if remove {
            install::uninstall(true).map(|removed| match removed {
                Some(path) => format!("Removed {}.", path.display()),
                None => "The shokai command wasn't installed.".into(),
            })
        } else {
            install::install(true).map(|installed| {
                let mut message = format!(
                    "Installed the shokai command at {}.",
                    installed.path.display()
                );
                if let Some(note) = installed.note {
                    message = format!("{message}\n{note}");
                }
                message
            })
        }
    });
    cx.spawn(async move |cx| {
        let result = task.await;
        cx.update(|cx| {
            let (message, failed) = match result {
                Ok(message) => (message, false),
                Err(error) if error.to_string() == "cancelled" => {
                    update_command_line(cx, |state| state.busy = false);
                    return;
                }
                Err(error) => (format!("Couldn't install the command: {error:#}"), true),
            };
            if let Some(window) = cx.active_window() {
                let text = message.clone();
                window
                    .update(cx, |_, window, cx| {
                        use gpui_kit::component::WindowExt as _;
                        window.push_notification(text, cx)
                    })
                    .ok();
            }
            update_command_line(cx, |state| {
                state.busy = false;
                state.message = Some((message, failed));
            });
            check_command_line(cx);
        });
    })
    .detach();
}

fn command_line_page() -> SettingPage {
    SettingPage::new("Command line").group(
        SettingGroup::new()
            .title("The shokai command")
            .description(
                "Use your saved connections from a terminal, in scripts, and from AI \
                 assistants over MCP. It shares this app's connections, projects and passwords.",
            )
            .item(SettingItem::render(move |_, _, cx| {
                let state = cx.try_global::<CommandLine>();
                let installed = state.and_then(|s| s.installed.clone());
                let busy = state.is_some_and(|s| s.busy);
                let message = state.and_then(|s| s.message.clone());
                let theme = cx.theme();
                let status = match &installed {
                    None => "Checking…".to_string(),
                    Some(None) => "Not installed.".to_string(),
                    Some(Some(path)) => format!("Installed at {}.", path.display()),
                };
                let is_installed = matches!(installed, Some(Some(_)));
                v_flex()
                    .gap_3()
                    .py_1()
                    .text_sm()
                    .child(
                        h_flex()
                            .gap_2()
                            .child(div().flex_1().child(status))
                            .when(is_installed, |this| {
                                this.child(
                                    Button::new("uninstall-cli")
                                        .ghost()
                                        .small()
                                        .label("Remove")
                                        .loading(busy)
                                        .on_click(|_, _, cx| command_line(true, cx)),
                                )
                            })
                            .child(
                                Button::new("install-cli")
                                    .small()
                                    .label(if is_installed { "Reinstall" } else { "Install" })
                                    .loading(busy)
                                    .on_click(|_, _, cx| command_line(false, cx)),
                            ),
                    )
                    .when_some(message, |this, (message, failed)| {
                        this.child(
                            div()
                                .text_xs()
                                .whitespace_normal()
                                .text_color(if failed {
                                    theme.danger
                                } else {
                                    theme.muted_foreground
                                })
                                .child(message),
                        )
                    })
                    .child(
                        v_flex()
                            .gap_1()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .font_family(theme.mono_font_family.clone())
                            .child("shokai query <connection> \"select …\"")
                            .child("shokai connection add <url> --name <name>")
                            .child("claude mcp add shokai -- shokai mcp")
                            .child("shokai --help"),
                    )
            })),
    )
}
