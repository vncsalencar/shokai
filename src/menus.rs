//! The menu bar, and the app-wide commands in it: quitting, hiding and the
//! window commands macOS users reach for by habit. The menus also list the
//! app's own commands with their shortcuts, which is where people look for
//! them first.

use gpui_kit::component::dock::ClosePanel;
use gpui_kit::component::input::{Copy, Cut, Paste, Redo, SelectAll, Undo};
use gpui_kit::*;

use crate::preferences::{InstallCommandLine, OpenPreferences, ZoomIn, ZoomOut, ZoomReset};
use crate::workspace::{
    NewNotebook, NewQueryTab, OpenFile, OpenPalette, ReloadTables, SaveFile, SaveFileAs,
    ShowHistory, ToggleFilters, ToggleSidebar,
};

actions!(app, [Quit, Hide, HideOthers, ShowAll, Minimize, ZoomWindow]);

pub fn init(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("cmd-q", Quit, None),
        KeyBinding::new("ctrl-q", Quit, None),
        KeyBinding::new("cmd-h", Hide, None),
        KeyBinding::new("alt-cmd-h", HideOthers, None),
        KeyBinding::new("cmd-m", Minimize, None),
    ]);
    // Quitting writes what is pending; see the workspace's quit handler.
    cx.on_action(|_: &Quit, cx| cx.quit());
    cx.on_action(|_: &Hide, cx| cx.hide());
    cx.on_action(|_: &HideOthers, cx| cx.hide_other_apps());
    cx.on_action(|_: &ShowAll, cx| cx.unhide_other_apps());
    cx.on_action(|_: &Minimize, cx| {
        if let Some(window) = cx.active_window() {
            window
                .update(cx, |_, window, _| window.minimize_window())
                .ok();
        }
    });
    cx.on_action(|_: &ZoomWindow, cx| {
        if let Some(window) = cx.active_window() {
            window.update(cx, |_, window, _| window.zoom_window()).ok();
        }
    });

    cx.set_menus([
        Menu::new("Shōkai").items([
            MenuItem::action("Preferences…", OpenPreferences),
            MenuItem::action("Install Command Line Tool…", InstallCommandLine),
            MenuItem::separator(),
            MenuItem::os_submenu("Services", SystemMenuType::Services),
            MenuItem::separator(),
            MenuItem::action("Hide Shōkai", Hide),
            MenuItem::action("Hide Others", HideOthers),
            MenuItem::action("Show All", ShowAll),
            MenuItem::separator(),
            MenuItem::action("Quit Shōkai", Quit),
        ]),
        Menu::new("File").items([
            MenuItem::action("New Query", NewQueryTab),
            MenuItem::action("New Notebook", NewNotebook),
            MenuItem::separator(),
            MenuItem::action("Open SQL File…", OpenFile),
            MenuItem::action("Save", SaveFile),
            MenuItem::action("Save As…", SaveFileAs),
            MenuItem::separator(),
            MenuItem::action("Close Tab", ClosePanel),
        ]),
        Menu::new("Edit").items([
            MenuItem::os_action("Undo", Undo, OsAction::Undo),
            MenuItem::os_action("Redo", Redo, OsAction::Redo),
            MenuItem::separator(),
            MenuItem::os_action("Cut", Cut, OsAction::Cut),
            MenuItem::os_action("Copy", Copy, OsAction::Copy),
            MenuItem::os_action("Paste", Paste, OsAction::Paste),
            MenuItem::os_action("Select All", SelectAll, OsAction::SelectAll),
        ]),
        Menu::new("View").items([
            MenuItem::action("Go to…", OpenPalette),
            MenuItem::action("Query History", ShowHistory),
            MenuItem::action("Filter Rows", ToggleFilters),
            MenuItem::action("Show or Hide Tables", ToggleSidebar),
            MenuItem::action("Reload Tables", ReloadTables),
            MenuItem::separator(),
            MenuItem::action("Bigger", ZoomIn),
            MenuItem::action("Smaller", ZoomOut),
            MenuItem::action("Actual Size", ZoomReset),
        ]),
        Menu::new("Window").items([
            MenuItem::action("Minimize", Minimize),
            MenuItem::action("Zoom", ZoomWindow),
        ]),
    ]);
}
