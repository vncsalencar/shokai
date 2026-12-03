//! Settings that persist between runs, kept as JSON next to the saved
//! connections: the window, and everything under Preferences.

use std::fs;

use gpui_kit::component::{Size, Theme, ThemeConfig, ThemeMode, ThemeRegistry};
use gpui_kit::{App, Bounds, Global, Pixels, SharedString, Window, WindowBounds, px};
use serde::{Deserialize, Serialize};

use crate::db::Limits;

const FILE_NAME: &str = "settings.json";

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct WindowSettings {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    #[serde(default)]
    pub maximized: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemePreference {
    /// Follow the system's light or dark appearance.
    #[default]
    System,
    Light,
    Dark,
}

impl ThemePreference {
    pub const ALL: [ThemePreference; 3] = [
        ThemePreference::System,
        ThemePreference::Light,
        ThemePreference::Dark,
    ];

    pub fn key(self) -> &'static str {
        match self {
            ThemePreference::System => "system",
            ThemePreference::Light => "light",
            ThemePreference::Dark => "dark",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            ThemePreference::System => "Follow the system",
            ThemePreference::Light => "Light",
            ThemePreference::Dark => "Dark",
        }
    }

    pub fn from_key(key: &str) -> Self {
        Self::ALL
            .into_iter()
            .find(|p| p.key() == key)
            .unwrap_or_default()
    }
}

/// How the SQL editors respond to keys.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EditorKeys {
    /// Ordinary editing: every key types.
    #[default]
    Standard,
    /// Vim: normal, insert and visual modes, operators and motions.
    Vim,
    /// Helix: selection first, then the action.
    Helix,
}

impl EditorKeys {
    pub const ALL: [EditorKeys; 3] = [EditorKeys::Standard, EditorKeys::Vim, EditorKeys::Helix];

    pub fn key(self) -> &'static str {
        match self {
            EditorKeys::Standard => "standard",
            EditorKeys::Vim => "vim",
            EditorKeys::Helix => "helix",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            EditorKeys::Standard => "Standard",
            EditorKeys::Vim => "Vim",
            EditorKeys::Helix => "Helix",
        }
    }

    pub fn from_key(key: &str) -> Self {
        Self::ALL
            .into_iter()
            .find(|k| k.key() == key)
            .unwrap_or_default()
    }
}

/// Everything under Preferences. Font names are empty for the default, and
/// sizes are in points before the UI scale is applied.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Appearance {
    pub theme_mode: ThemePreference,
    /// The theme used in light mode, by name; empty for the default.
    pub light_theme: String,
    pub dark_theme: String,

    /// Multiplies every text size. 1.0 is 100%.
    pub ui_scale: f32,
    pub ui_font: String,
    /// The base size the rest of the UI is relative to; most text is 87% of it.
    pub ui_font_size: f32,
    pub ui_line_height: f32,

    pub table_font: String,
    pub table_font_size: f32,
    /// Row height, as a multiple of the font size.
    pub table_line_height: f32,

    pub editor_font: String,
    pub editor_font_size: f32,
    pub editor_line_height: f32,
    /// Vim or Helix keys in the SQL editors, or plain typing.
    pub editor_keys: EditorKeys,

    /// Open the notebook, rather than a query tab, when a connection opens.
    pub open_notebook_on_connect: bool,
    /// Open the project or connection left open, when the app starts.
    pub reopen_on_launch: bool,
}

impl Default for Appearance {
    fn default() -> Self {
        Self {
            theme_mode: ThemePreference::System,
            light_theme: String::new(),
            dark_theme: String::new(),
            ui_scale: 1.0,
            ui_font: String::new(),
            ui_font_size: 16.0,
            ui_line_height: 1.3,
            table_font: String::new(),
            table_font_size: 13.0,
            table_line_height: 1.6,
            editor_font: String::new(),
            editor_font_size: 14.0,
            editor_line_height: 1.5,
            editor_keys: EditorKeys::Standard,
            open_notebook_on_connect: false,
            reopen_on_launch: true,
        }
    }
}

/// What the theme used before any preference touched it, so "default" can
/// mean the platform's fonts rather than whatever was set last.
#[derive(Clone)]
struct ThemeDefaults {
    font_family: SharedString,
    mono_font_family: SharedString,
}

impl Global for ThemeDefaults {}

impl Appearance {
    /// Applies everything: theme files, light or dark mode, then fonts.
    /// Fonts go last because loading a theme can carry its own.
    pub fn apply(&self, cx: &mut App) {
        let registry = ThemeRegistry::global(cx);
        let pick = |name: &str, fallback: &std::rc::Rc<ThemeConfig>| {
            registry
                .themes()
                .get(name)
                .cloned()
                .unwrap_or_else(|| fallback.clone())
        };
        let light = pick(&self.light_theme, registry.default_light_theme());
        let dark = pick(&self.dark_theme, registry.default_dark_theme());
        Theme::update(cx, |theme| {
            theme.apply_config(&light);
            theme.apply_config(&dark);
        });
        self.sync_mode(None, cx);
    }

    /// Switches between light and dark as the preference says, and re-applies
    /// the fonts, since the switch reloads the theme file for that mode.
    pub fn sync_mode(&self, window: Option<&mut Window>, cx: &mut App) {
        match self.theme_mode {
            ThemePreference::System => Theme::sync_system_appearance(window, cx),
            ThemePreference::Light => Theme::change(ThemeMode::Light, window, cx),
            ThemePreference::Dark => Theme::change(ThemeMode::Dark, window, cx),
        }
        self.apply_fonts(cx);
    }

    fn apply_fonts(&self, cx: &mut App) {
        let defaults = cx.global::<ThemeDefaults>().clone();
        let font_size = px(self.ui_font_size * self.ui_scale);
        let font_family = family(&self.ui_font, &defaults.font_family);
        Theme::update(cx, |theme| {
            theme.font_size = font_size;
            theme.font_family = font_family;
            theme.mono_font_family = defaults.mono_font_family.clone();
        });
    }

    pub fn ui_line_height(&self) -> f32 {
        self.ui_line_height
    }

    pub fn table_font_family(&self, cx: &App) -> SharedString {
        family(
            &self.table_font,
            &cx.global::<ThemeDefaults>().mono_font_family,
        )
    }

    pub fn table_text_size(&self) -> Pixels {
        px(self.table_font_size * self.ui_scale)
    }

    /// The grid row size nearest to the font size times the line height,
    /// or exactly that once it outgrows the largest preset.
    pub fn table_size(&self) -> Size {
        let wanted = self.table_font_size * self.ui_scale * self.table_line_height + 8.;
        if wanted > 44. {
            return Size::Size(px(wanted.round()));
        }
        [
            (Size::XSmall, 26.),
            (Size::Small, 30.),
            (Size::Medium, 32.),
            (Size::Large, 40.),
        ]
        .into_iter()
        .min_by(|a, b| (a.1 - wanted).abs().total_cmp(&(b.1 - wanted).abs()))
        .map(|(size, _)| size)
        .unwrap_or(Size::Small)
    }

    /// Roughly how wide one character of the table font is, for sizing
    /// columns to their content.
    pub fn table_char_width(&self) -> f32 {
        self.table_font_size * self.ui_scale * 0.6
    }

    pub fn editor_font_family(&self, cx: &App) -> SharedString {
        family(
            &self.editor_font,
            &cx.global::<ThemeDefaults>().mono_font_family,
        )
    }

    pub fn editor_text_size(&self) -> Pixels {
        px(self.editor_font_size * self.ui_scale)
    }

    pub fn editor_line_height(&self) -> f32 {
        self.editor_line_height
    }
}

fn family(chosen: &str, default: &SharedString) -> SharedString {
    if chosen.is_empty() {
        default.clone()
    } else {
        chosen.to_string().into()
    }
}

/// How much of a query's result is kept, under Preferences, Queries.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ResultLimits {
    pub max_rows: u32,
    /// Megabytes of text a result keeps.
    pub max_megabytes: u32,
    /// Kilobytes of one value shown; longer values are cut.
    pub value_kilobytes: u32,
}

impl Default for ResultLimits {
    fn default() -> Self {
        let limits = Limits::default();
        Self {
            max_rows: limits.max_rows as u32,
            max_megabytes: (limits.max_bytes / (1024 * 1024)) as u32,
            value_kilobytes: (limits.cell_bytes / 1024) as u32,
        }
    }
}

impl ResultLimits {
    /// The limits as queries take them. A zero, from a hand-edited file,
    /// would keep nothing at all, so it counts as one.
    pub fn limits(&self) -> Limits {
        Limits {
            max_rows: self.max_rows.max(1) as usize,
            max_bytes: self.max_megabytes.max(1) as usize * 1024 * 1024,
            cell_bytes: self.value_kilobytes.max(1) as usize * 1024,
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub window: Option<WindowSettings>,
    pub appearance: Appearance,
    pub results: ResultLimits,
    /// What was open when the app last quit; cleared by closing it.
    pub last_opened: Option<LastOpened>,
    pub value_panel: ValuePanelSettings,
}

/// The panel beside a grid that shows the selected value in full.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ValuePanelSettings {
    pub open: bool,
    /// In pixels.
    pub width: f32,
    pub mode: PanelMode,
}

impl Default for ValuePanelSettings {
    fn default() -> Self {
        Self {
            open: false,
            width: 420.,
            mode: PanelMode::Value,
        }
    }
}

/// What the value panel shows of the selection.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PanelMode {
    /// The selected value, in an editor.
    #[default]
    Value,
    /// Every column of the selected row.
    Row,
}

/// A saved project or connection, by id.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase", tag = "kind", content = "id")]
pub enum LastOpened {
    Project(String),
    Connection(String),
}

impl Global for Settings {}

impl Settings {
    /// Loads the settings into the app, remembers the theme's own fonts as the
    /// defaults, and applies the appearance.
    pub fn init(cx: &mut App) {
        let theme = Theme::global(cx);
        cx.set_global(ThemeDefaults {
            font_family: theme.font_family.clone(),
            mono_font_family: theme.mono_font_family.clone(),
        });
        let settings = Self::load();
        settings.appearance.apply(cx);
        cx.set_global(settings);
    }

    pub fn global(cx: &App) -> &Settings {
        cx.global::<Settings>()
    }

    pub fn appearance(cx: &App) -> &Appearance {
        &cx.global::<Settings>().appearance
    }

    /// The limits a query run now should keep to.
    pub fn result_limits(cx: &App) -> Limits {
        cx.global::<Settings>().results.limits()
    }

    /// Changes the settings, saves them, and applies whatever changed.
    pub fn update(cx: &mut App, edit: impl FnOnce(&mut Settings)) {
        let before = cx.global::<Settings>().appearance.clone();
        edit(cx.global_mut::<Settings>());
        let settings = cx.global::<Settings>().clone();
        settings.save();
        if settings.appearance != before {
            settings.appearance.apply(cx);
            cx.refresh_windows();
        }
    }

    /// Loads the settings, or the defaults when there are none or they
    /// can't be read. Settings are never worth failing to start over.
    pub fn load() -> Self {
        let Some(path) = crate::paths::config_dir().map(|dir| dir.join(FILE_NAME)) else {
            return Self::default();
        };
        match fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text).unwrap_or_else(|error| {
                tracing::warn!(%error, path = %path.display(), "settings unreadable; using defaults");
                Self::default()
            }),
            Err(_) => Self::default(),
        }
    }

    pub fn save(&self) {
        let Some(dir) = crate::paths::config_dir() else {
            return;
        };
        let result = fs::create_dir_all(&dir).and_then(|()| {
            let json = serde_json::to_string_pretty(self)?;
            let path = dir.join(FILE_NAME);
            let temp = path.with_extension("json.tmp");
            fs::write(&temp, json)?;
            fs::rename(&temp, &path)
        });
        if let Err(error) = result {
            tracing::warn!(%error, "couldn't save settings");
        }
    }

    /// The window bounds to open with: the saved ones if they still land on
    /// a connected display, otherwise `None` for the caller's default.
    pub fn window_bounds(&self, cx: &App) -> Option<WindowBounds> {
        let saved = self.window?;
        let bounds = Bounds {
            origin: gpui_kit::point(px(saved.x), px(saved.y)),
            size: gpui_kit::size(px(saved.width), px(saved.height)),
        };
        let on_screen = cx
            .displays()
            .iter()
            .any(|display| display.bounds().intersects(&bounds));
        if !on_screen || saved.width < 200. || saved.height < 200. {
            return None;
        }
        Some(if saved.maximized {
            WindowBounds::Maximized(bounds)
        } else {
            WindowBounds::Windowed(bounds)
        })
    }

    pub fn remember_window(&mut self, bounds: WindowBounds) {
        let (bounds, maximized): (Bounds<Pixels>, bool) = match bounds {
            WindowBounds::Windowed(bounds) => (bounds, false),
            WindowBounds::Maximized(bounds) => (bounds, true),
            // Fullscreen is a mode, not a size; keep whatever was saved.
            WindowBounds::Fullscreen(_) => return,
        };
        self.window = Some(WindowSettings {
            x: bounds.origin.x.into(),
            y: bounds.origin.y.into(),
            width: bounds.size.width.into(),
            height: bounds.size.height.into(),
            maximized,
        });
    }
}

/// A length as it looks at 1.4× scale with 16 px interface text, the size
/// the layout was tuned at, turned into rems so it grows and shrinks with
/// the UI scale and font size along with the text.
pub fn ui_px(px: f32) -> gpui_kit::Rems {
    gpui_kit::rems(px / (16. * 1.4))
}
