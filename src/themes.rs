//! Themes: the ones bundled with the app, and any the user drops into the
//! `themes` folder of the config directory, which is watched for changes.

use gpui_kit::App;
use gpui_kit::component::ThemeRegistry;

/// The themes compiled in. See `assets/themes/README.md` for where they're from.
const BUNDLED: &[(&str, &str)] = &[
    ("ayu", include_str!("../assets/themes/ayu.json")),
    (
        "catppuccin",
        include_str!("../assets/themes/catppuccin.json"),
    ),
    (
        "everforest",
        include_str!("../assets/themes/everforest.json"),
    ),
    ("flexoki", include_str!("../assets/themes/flexoki.json")),
    ("gruvbox", include_str!("../assets/themes/gruvbox.json")),
    (
        "macos-classic",
        include_str!("../assets/themes/macos-classic.json"),
    ),
    ("solarized", include_str!("../assets/themes/solarized.json")),
    (
        "tokyonight",
        include_str!("../assets/themes/tokyonight.json"),
    ),
];

/// Loads the bundled themes and starts watching the user's theme folder.
/// `on_load` runs after the folder is read, and again whenever it changes,
/// so the chosen theme can be re-applied.
pub fn init(cx: &mut App, on_load: impl Fn(&mut App) + 'static) {
    load_bundled(cx);
    if let Some(dir) = user_dir()
        && let Err(error) = ThemeRegistry::watch_dir(dir, cx, move |cx| {
            // Reading the folder drops every theme that didn't come from it,
            // so the bundled ones go back in before the choice is re-applied.
            load_bundled(cx);
            on_load(cx);
        })
    {
        tracing::warn!(%error, "couldn't watch the themes folder");
    }
}

fn load_bundled(cx: &mut App) {
    let registry = ThemeRegistry::global_mut(cx);
    for (name, json) in BUNDLED {
        if let Err(error) = registry.load_themes_from_str(json) {
            tracing::warn!(theme = name, %error, "bundled theme failed to load");
        }
    }
}

/// The folder user themes are read from.
pub fn user_dir() -> Option<std::path::PathBuf> {
    let dir = crate::paths::config_dir()?.join("themes");
    std::fs::create_dir_all(&dir).ok()?;
    Some(dir)
}
