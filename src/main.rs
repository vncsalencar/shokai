// Release builds on Windows open no console window next to the app.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[cfg(feature = "gui")]
mod app;
#[cfg(feature = "gui")]
mod assets;
mod cli;
#[cfg(feature = "gui")]
mod connections;
mod db;
mod logging;
mod mcp;
#[cfg(feature = "gui")]
mod menus;
mod notebooks;
mod paths;
#[cfg(feature = "gui")]
mod preferences;
#[cfg(feature = "gui")]
mod session;
#[cfg(feature = "gui")]
mod settings;
#[cfg(feature = "gui")]
mod themes;
#[cfg(feature = "gui")]
mod workspace;

// Without the window, only the parts the command line and the MCP server use.
#[cfg(not(feature = "gui"))]
mod connections {
    pub mod secrets;
    mod store;
    pub use secrets::fill_secrets;
    pub use store::{Project, Safety, SavedConnection, Store, Tag, default_name};
}
#[cfg(not(feature = "gui"))]
mod workspace {
    pub mod export;
    pub mod history;
}

#[cfg(feature = "gui")]
use gpui_kit::component::TitleBar;
#[cfg(feature = "gui")]
use gpui_kit::*;

#[cfg(feature = "gui")]
use settings::Settings;

fn main() -> std::process::ExitCode {
    // Started by ssh to answer a password prompt for a tunnel.
    if db::askpass() {
        return std::process::ExitCode::SUCCESS;
    }
    // Anything typed after the name may print: help, a version, or a
    // command's output.
    if std::env::args_os().len() > 1 {
        cli::attach_console();
    }
    let args = <cli::Cli as clap::Parser>::parse();
    if let Some(command) = args.command {
        let _log_guard = logging::init(true);
        tracing::info!(version = env!("CARGO_PKG_VERSION"), "command line");
        return cli::run(command);
    }
    run_app(args.target)
}

/// Opens the app's window, connecting to `initial` when given.
#[cfg(feature = "gui")]
fn run_app(initial: Option<String>) -> std::process::ExitCode {
    let _log_guard = logging::init(false);
    tracing::info!(version = env!("CARGO_PKG_VERSION"), "starting");

    let app = gpui_kit::application().with_assets(assets::AppAssets);
    // On macOS the app keeps running after its window closes; clicking the
    // Dock icon then asks for a window again.
    app.on_reopen(|cx| {
        if let Some(handle) = main_window(cx)
            && handle
                .update(cx, |_, window, _| window.activate_window())
                .is_ok()
        {
            return;
        }
        open_main_window(None, cx);
    });
    app.run(move |cx| {
        gpui_kit::init(cx);
        workspace::init(cx);
        connections::init(cx);
        preferences::init(cx);
        menus::init(cx);
        // User themes load in the background; re-apply once they have, so
        // a chosen theme that lives in the folder takes effect.
        themes::init(cx, |cx| Settings::appearance(cx).clone().apply(cx));
        Settings::init(cx);

        // The window remembers where it was when it closes or the app quits.
        cx.on_app_quit(|cx| {
            if let Some(handle) = main_window(cx) {
                let bounds = handle.update(cx, |_, window, _| window.window_bounds());
                if let Ok(bounds) = bounds {
                    Settings::update(cx, |settings| settings.remember_window(bounds));
                }
            }
            async {}
        })
        .detach();

        open_main_window(initial, cx);
    });
    std::process::ExitCode::SUCCESS
}

/// Built without the window: there is nothing to open.
#[cfg(not(feature = "gui"))]
fn run_app(initial: Option<String>) -> std::process::ExitCode {
    if initial.is_some() {
        eprintln!("This shokai has no app window to open it in: it was built without the gui feature.\n");
    }
    let _ = <cli::Cli as clap::CommandFactory>::command().print_help();
    std::process::ExitCode::from(2)
}

#[cfg(feature = "gui")]
/// The open main window, if any. Other windows (Preferences) can outlive it.
struct MainWindow(Option<AnyWindowHandle>);

#[cfg(feature = "gui")]
impl Global for MainWindow {}

#[cfg(feature = "gui")]
fn main_window(cx: &App) -> Option<AnyWindowHandle> {
    cx.try_global::<MainWindow>().and_then(|w| w.0)
}

#[cfg(feature = "gui")]
fn open_main_window(initial: Option<String>, cx: &mut App) {
    let bounds = Settings::global(cx).window_bounds(cx).unwrap_or_else(|| {
        WindowBounds::Windowed(Bounds::centered(None, size(px(1280.), px(820.)), cx))
    });
    let mut options = WindowOptions {
        window_bounds: Some(bounds),
        window_min_size: Some(size(px(720.), px(480.))),
        ..TitleBar::window_options()
    };
    if let Some(titlebar) = &mut options.titlebar {
        titlebar.title = Some("Shōkai".into());
    }

    let (handle, _) = gpui_kit::open_window(options, cx, |window, cx| {
        // Follow the system's light or dark appearance, when that is
        // the preference.
        Settings::appearance(cx).clone().sync_mode(Some(window), cx);
        window
            .observe_window_appearance(|window, cx| {
                Settings::appearance(cx).clone().sync_mode(Some(window), cx);
            })
            .detach();
        window.on_window_should_close(cx, |window, cx| {
            let bounds = window.window_bounds();
            Settings::update(cx, |settings| settings.remember_window(bounds));
            cx.set_global(MainWindow(None));
            true
        });
        cx.new(|cx| app::Shokai::new(initial, window, cx))
    })
    .expect("failed to open window");
    cx.set_global(MainWindow(Some(handle)));
    cx.activate(true);
}
