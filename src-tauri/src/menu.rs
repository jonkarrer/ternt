//! Native menu. Browser shortcuts live here as accelerators so they work no
//! matter which webview (UI or page) has keyboard focus.

use tauri::{
    AppHandle, Manager, Wry,
    menu::{CheckMenuItem, IsMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu},
};

use crate::{
    browser::{self, TabKind, Zone},
    model::SPACE_COLORS,
    palette,
    panes::Direction,
    prefs::Zoom,
    settings, welcome,
};

/// The title `native::fix_zoom_menu` finds the item by.
pub const ZOOM_IN: &str = "Zoom In";

pub fn build(app: &AppHandle) -> tauri::Result<Menu<Wry>> {
    let app_menu = Submenu::with_items(
        app,
        "Ternt",
        true,
        &[
            &PredefinedMenuItem::about(app, None, None)?,
            &MenuItem::with_id(
                app,
                "check-updates",
                "Check for Updates…",
                true,
                None::<&str>,
            )?,
            &PredefinedMenuItem::separator(app)?,
            &MenuItem::with_id(app, "settings", "Settings…", true, Some("CmdOrCtrl+,"))?,
            &MenuItem::with_id(
                app,
                "make-default-browser",
                "Make Default Browser…",
                true,
                None::<&str>,
            )?,
            &PredefinedMenuItem::separator(app)?,
            &MenuItem::with_id(app, "hide-app", "Hide Ternt", true, Some("CmdOrCtrl+H"))?,
            &PredefinedMenuItem::hide_others(app, None)?,
            &PredefinedMenuItem::show_all(app, None)?,
            &PredefinedMenuItem::separator(app)?,
            &PredefinedMenuItem::quit(app, None)?,
        ],
    )?;

    let file = Submenu::with_items(
        app,
        "File",
        true,
        &[
            &MenuItem::with_id(app, "new-tab", "New Tab", true, Some("CmdOrCtrl+T"))?,
            &MenuItem::with_id(
                app,
                "new-terminal",
                "New Terminal Tab",
                true,
                Some("CmdOrCtrl+Alt+T"),
            )?,
            &MenuItem::with_id(
                app,
                "open-location",
                "Open Location…",
                true,
                Some("CmdOrCtrl+L"),
            )?,
            &PredefinedMenuItem::separator(app)?,
            &MenuItem::with_id(app, "close-tab", "Close Tab", true, Some("CmdOrCtrl+W"))?,
            &MenuItem::with_id(
                app,
                "reopen-tab",
                "Reopen Closed Tab",
                true,
                Some("CmdOrCtrl+Shift+T"),
            )?,
        ],
    )?;

    let tab_numbers = (1..=9)
        .map(|n| {
            let label = if n == 9 {
                "Select Last Tab".into()
            } else {
                format!("Select Tab {n}")
            };
            MenuItem::with_id(
                app,
                format!("select-tab-{n}"),
                label,
                true,
                Some(&format!("CmdOrCtrl+{n}")),
            )
        })
        .collect::<tauri::Result<Vec<_>>>()?;
    let next = MenuItem::with_id(app, "next-tab", "Next Tab", true, Some("Ctrl+Tab"))?;
    let previous = MenuItem::with_id(
        app,
        "previous-tab",
        "Previous Tab",
        true,
        Some("Ctrl+Shift+Tab"),
    )?;
    let separator = PredefinedMenuItem::separator(app)?;
    let mut tab_items: Vec<&dyn IsMenuItem<Wry>> = vec![&next, &previous, &separator];
    tab_items.extend(tab_numbers.iter().map(|item| item as &dyn IsMenuItem<Wry>));
    let tabs = Submenu::with_items(app, "Tabs", true, &tab_items)?;

    // Without these predefined items, copy/paste don't work in macOS webviews.
    let edit = Submenu::with_items(
        app,
        "Edit",
        true,
        &[
            &PredefinedMenuItem::undo(app, None)?,
            &PredefinedMenuItem::redo(app, None)?,
            &PredefinedMenuItem::separator(app)?,
            &PredefinedMenuItem::cut(app, None)?,
            &PredefinedMenuItem::copy(app, None)?,
            &PredefinedMenuItem::paste(app, None)?,
            &PredefinedMenuItem::select_all(app, None)?,
            &PredefinedMenuItem::separator(app)?,
            &MenuItem::with_id(app, "find", "Find…", true, Some("CmdOrCtrl+F"))?,
            &MenuItem::with_id(app, "find-next", "Find Next", true, Some("CmdOrCtrl+G"))?,
            &MenuItem::with_id(
                app,
                "find-previous",
                "Find Previous",
                true,
                Some("CmdOrCtrl+Shift+G"),
            )?,
            &MenuItem::with_id(
                app,
                "find-selection",
                "Use Selection for Find",
                true,
                Some("CmdOrCtrl+E"),
            )?,
        ],
    )?;

    let view = Submenu::with_items(
        app,
        "View",
        true,
        &[
            &MenuItem::with_id(
                app,
                "toggle-sidebar",
                "Toggle Sidebar",
                true,
                Some("CmdOrCtrl+S"),
            )?,
            &MenuItem::with_id(
                app,
                "split-terminal",
                "Split View with New Terminal",
                true,
                Some("CmdOrCtrl+Alt+Backslash"),
            )?,
            &MenuItem::with_id(app, "unsplit", "Ungroup Tabs", true, None::<&str>)?,
            &MenuItem::with_id(app, "explore", "Explore Tabs", true, Some("Ctrl+F"))?,
            &PredefinedMenuItem::separator(app)?,
            &MenuItem::with_id(app, "reload", "Reload Page", true, Some("CmdOrCtrl+R"))?,
            &MenuItem::with_id(
                app,
                "hard-reload",
                "Reload Page Without Cache",
                true,
                Some("CmdOrCtrl+Shift+R"),
            )?,
            &MenuItem::with_id(app, "back", "Back", true, Some("CmdOrCtrl+["))?,
            &MenuItem::with_id(app, "forward", "Forward", true, Some("CmdOrCtrl+]"))?,
            &MenuItem::with_id(
                app,
                "devtools",
                "Developer Tools",
                true,
                Some("CmdOrCtrl+Alt+I"),
            )?,
            &PredefinedMenuItem::separator(app)?,
            &MenuItem::with_id(app, "zoom-reset", "Actual Size", true, Some("CmdOrCtrl+0"))?,
            &MenuItem::with_id(app, "zoom-in", ZOOM_IN, true, None::<&str>)?,
            // Twice, for ⌘+ and ⌘= (see `native::fix_zoom_menu`).
            &MenuItem::with_id(app, "zoom-in", ZOOM_IN, true, None::<&str>)?,
            &MenuItem::with_id(app, "zoom-out", "Zoom Out", true, Some("CmdOrCtrl+-"))?,
            &PredefinedMenuItem::separator(app)?,
            &PredefinedMenuItem::fullscreen(app, None)?,
        ],
    )?;

    // ⌘[ and ⌘] (Back, Forward) also move between panes when a terminal is
    // active, as in iTerm and Ghostty.
    let terminal = Submenu::with_items(
        app,
        "Terminal",
        true,
        &[
            &MenuItem::with_id(app, "split-right", "Split Right", true, Some("CmdOrCtrl+D"))?,
            &MenuItem::with_id(
                app,
                "split-down",
                "Split Down",
                true,
                Some("CmdOrCtrl+Shift+D"),
            )?,
            &PredefinedMenuItem::separator(app)?,
            &MenuItem::with_id(app, "next-pane", "Next Pane", true, None::<&str>)?,
            &MenuItem::with_id(app, "previous-pane", "Previous Pane", true, None::<&str>)?,
        ],
    )?;

    let window = Submenu::with_items(
        app,
        "Window",
        true,
        &[
            &PredefinedMenuItem::minimize(app, None)?,
            &PredefinedMenuItem::maximize(app, None)?,
        ],
    )?;

    let space_numbers = (1..=9)
        .map(|n| {
            MenuItem::with_id(
                app,
                format!("select-space-{n}"),
                format!("Space {n}"),
                true,
                Some(&format!("Ctrl+{n}")),
            )
        })
        .collect::<tauri::Result<Vec<_>>>()?;
    let new_space = MenuItem::with_id(app, "new-space", "New Space", true, None::<&str>)?;
    let new_folder = MenuItem::with_id(app, "new-folder", "New Folder", true, None::<&str>)?;
    let next_space = MenuItem::with_id(
        app,
        "next-space",
        "Next Space",
        true,
        Some("CmdOrCtrl+Alt+Right"),
    )?;
    let previous_space = MenuItem::with_id(
        app,
        "previous-space",
        "Previous Space",
        true,
        Some("CmdOrCtrl+Alt+Left"),
    )?;
    let space_separator = PredefinedMenuItem::separator(app)?;
    let mut space_items: Vec<&dyn IsMenuItem<Wry>> = vec![
        &new_space,
        &new_folder,
        &space_separator,
        &next_space,
        &previous_space,
        &separator,
    ];
    space_items.extend(
        space_numbers
            .iter()
            .map(|item| item as &dyn IsMenuItem<Wry>),
    );
    let spaces = Submenu::with_items(app, "Spaces", true, &space_items)?;

    let help = Submenu::with_items(
        app,
        "Help",
        true,
        &[
            &MenuItem::with_id(app, "help", "Shortcuts and How-Tos", true, Some("Ctrl+H"))?,
            &MenuItem::with_id(app, "welcome", "Welcome to Ternt", true, None::<&str>)?,
            &PredefinedMenuItem::separator(app)?,
            &MenuItem::with_id(app, "license", "License", true, None::<&str>)?,
            &MenuItem::with_id(
                app,
                "third-party",
                "Third-Party Licenses",
                true,
                None::<&str>,
            )?,
        ],
    )?;

    Menu::with_items(
        app,
        &[
            &app_menu, &file, &edit, &view, &terminal, &tabs, &spaces, &window, &help,
        ],
    )
}

pub fn handle(app: &AppHandle, event: MenuEvent) {
    let id = event.id().0.clone();
    // ⌃F is the shell's forward-char (and less's page down), ⌃H its
    // backspace: pressed in a terminal, they go there rather than starting
    // Explore Tabs or the help sheet.
    #[cfg(target_os = "macos")]
    if ((id == "explore" && !browser::exploring(app)) || id == "help")
        && browser::main_window(app)
            .is_ok_and(|window| crate::native::key_pressed_in_terminal(&window))
    {
        return run_action(app, format!("terminal-{id}"));
    }
    run_action(app, id)
}

pub fn run_action(app: &AppHandle, id: String) {
    let app = app.clone();
    // Menu events arrive on the main thread; webview operations block on it,
    // so run them from a worker.
    tauri::async_runtime::spawn(async move {
        let result = match id.as_str() {
            "new-tab" => palette::open(&app, palette::Mode::NewTab),
            "open-location" => palette::open(&app, palette::Mode::Edit),
            "new-terminal" => browser::open_terminal(&app).map(|_| ()),
            "close-tab"
                if settings::close_if_focused(&app) || crate::little::close_if_focused(&app) =>
            {
                Ok(())
            }
            "close-tab" => browser::close_active_tab(&app),
            "settings" => settings::open(&app),
            "make-default-browser" => {
                if let Err(err) = settings::make_default_browser(app.clone()).await {
                    eprintln!("couldn't ask to be the default browser: {err}");
                }
                Ok(())
            }
            "help" => palette::toggle_help(&app),
            #[cfg(target_os = "macos")]
            "hide-app" => app.hide(),
            "reload" => browser::reload_active(&app),
            "hard-reload" => browser::hard_reload_active(&app),
            #[cfg(target_os = "macos")]
            "find" => browser::find_active(&app, crate::native::Find::Show),
            #[cfg(target_os = "macos")]
            "find-next" => browser::find_active(&app, crate::native::Find::Next),
            #[cfg(target_os = "macos")]
            "find-previous" => browser::find_active(&app, crate::native::Find::Previous),
            #[cfg(target_os = "macos")]
            "find-selection" => browser::find_active(&app, crate::native::Find::UseSelection),
            "zoom-in" => browser::zoom_active(&app, Zoom::In),
            "zoom-out" => browser::zoom_active(&app, Zoom::Out),
            "zoom-reset" => browser::zoom_active(&app, Zoom::Reset),
            "devtools" => {
                browser::toggle_devtools(&app);
                Ok(())
            }
            "back" if browser::cycle_pane(&app, -1) => Ok(()),
            "forward" if browser::cycle_pane(&app, 1) => Ok(()),
            "back" => browser::back_active(&app),
            "forward" => browser::forward_active(&app),
            "split-right" => browser::split_pane(&app, Direction::Right),
            "split-down" => browser::split_pane(&app, Direction::Down),
            "next-pane" => {
                browser::cycle_pane(&app, 1);
                Ok(())
            }
            "previous-pane" => {
                browser::cycle_pane(&app, -1);
                Ok(())
            }
            "reopen-tab" => browser::reopen_closed_tab(&app, None),
            "clear-today" => browser::clear_today(&app),
            "check-updates" => {
                if let Err(err) = crate::updater::check(&app, true).await {
                    eprintln!("update check failed: {err}");
                }
                Ok(())
            }
            "clear-history" => {
                crate::history::clear(&app, browser::active_profile(&app).as_deref());
                Ok(())
            }
            #[cfg(target_os = "macos")]
            "copy-url" => {
                if let Some(url) = browser::active_tab_url(&app) {
                    crate::native::copy_to_clipboard(&app, url);
                }
                Ok(())
            }
            "toggle-sidebar" => browser::toggle_sidebar(&app),
            "split-terminal" => browser::split_with_new_terminal(&app),
            "unsplit" => browser::end_group_of_active(&app),
            "welcome" => welcome::open(&app),
            "license" => welcome::open_page(&app, welcome::LICENSE_URL),
            "third-party" => welcome::open_page(&app, welcome::THIRD_PARTY_URL),
            // ⌃F typed in a terminal (see `handle`).
            "terminal-explore" => browser::type_in_terminal(&app, "\x06"),
            "terminal-help" => browser::type_in_terminal(&app, "\x08"),
            "explore" => browser::toggle_explore(&app),
            "next-tab" => browser::cycle_tab(&app, 1),
            "previous-tab" => browser::cycle_tab(&app, -1),
            "new-space" => browser::new_space(&app).map(|_| ()),
            "new-folder" => browser::new_folder(&app)
                .map_or(Ok(()), |id| browser::request_rename(&app, "folder", id)),
            "next-space" => browser::cycle_space(&app, 1),
            "previous-space" => browser::cycle_space(&app, -1),
            id if id.starts_with("select-space-") => match id["select-space-".len()..].parse() {
                Ok(n) => browser::select_space_number(&app, n),
                Err(_) => Ok(()),
            },
            id if id.starts_with("select-tab-") => match id["select-tab-".len()..].parse() {
                Ok(n) => browser::select_tab_number(&app, n),
                Err(_) => Ok(()),
            },
            id if id.starts_with("ctx-") => run_context_action(&app, id),
            _ => Ok(()),
        };
        if let Err(err) = result {
            eprintln!("menu action {id} failed: {err}");
        }
    });
}

/// Run a menu action from the UI (sidebar buttons, command bar entries), so
/// every action has one implementation whether clicked, typed or pressed.
#[tauri::command]
pub fn menu_action(app: AppHandle, id: String) {
    run_action(&app, id);
}

// --- Context menus -----------------------------------------------------------
//
// Item ids carry their target and argument: `ctx-<action>:<id>[:<arg>]`, and
// are dispatched by `run_context_action` through the normal menu event path.

fn item(app: &AppHandle, id: String, label: &str) -> tauri::Result<MenuItem<Wry>> {
    MenuItem::with_id(app, id, label, true, None::<&str>)
}

fn popup(app: &AppHandle, menu: tauri::Result<Menu<Wry>>) -> Result<(), String> {
    let menu = menu.map_err(|e| e.to_string())?;
    let window = app.get_window(browser::MAIN_WINDOW).ok_or("no window")?;
    window.popup_menu(&menu).map_err(|e| e.to_string())
}

/// Right-click menu for a tab in the sidebar.
#[tauri::command]
pub async fn tab_context_menu(app: AppHandle, id: u32) -> Result<(), String> {
    let info = browser::tab_menu_info(&app, id).ok_or("no such tab")?;
    let build = || -> tauri::Result<Menu<Wry>> {
        let menu = Menu::new(&app)?;
        if info.kind == TabKind::Web {
            let (fav_action, fav_label) = match info.zone {
                Zone::Favorite => ("ctx-today", "Remove from Favorites"),
                _ => ("ctx-favorite", "Add to Favorites"),
            };
            menu.append(&item(&app, format!("{fav_action}:{id}"), fav_label)?)?;
            let (pin_action, pin_label) = match info.zone {
                Zone::Pinned => ("ctx-today", "Unpin Tab"),
                _ => ("ctx-pin", "Pin Tab"),
            };
            menu.append(&item(&app, format!("{pin_action}:{id}"), pin_label)?)?;

            let folders = Submenu::new(&app, "Move to Folder", true)?;
            for (folder, name) in &info.folders {
                let enabled = info.folder != Some(*folder);
                folders.append(&MenuItem::with_id(
                    &app,
                    format!("ctx-move-folder:{id}:{folder}"),
                    name,
                    enabled,
                    None::<&str>,
                )?)?;
            }
            if !info.folders.is_empty() {
                folders.append(&PredefinedMenuItem::separator(&app)?)?;
            }
            folders.append(&item(&app, format!("ctx-new-folder:{id}"), "New Folder")?)?;
            menu.append(&folders)?;
            if info.folder.is_some() {
                menu.append(&item(&app, format!("ctx-pin:{id}"), "Remove from Folder")?)?;
            }
            menu.append(&PredefinedMenuItem::separator(&app)?)?;
            menu.append(&item(&app, format!("ctx-duplicate:{id}"), "Duplicate Tab")?)?;
            menu.append(&item(&app, format!("ctx-copy-link:{id}"), "Copy Link")?)?;
            menu.append(&PredefinedMenuItem::separator(&app)?)?;
        }
        // Favorites are tiles: there's no title to edit.
        if info.zone != Zone::Favorite {
            menu.append(&item(&app, format!("ctx-rename-tab:{id}"), "Rename Tab…")?)?;
            menu.append(&PredefinedMenuItem::separator(&app)?)?;
        }
        if info.can_split {
            menu.append(&item(
                &app,
                format!("ctx-split:{id}"),
                "Open in Split View",
            )?)?;
        }
        if info.split {
            menu.append(&item(
                &app,
                format!("ctx-unsplit:{id}"),
                "Remove from Group",
            )?)?;
        }
        if info.can_split || info.split {
            menu.append(&PredefinedMenuItem::separator(&app)?)?;
        }
        let close_label = if info.zone == Zone::Today {
            "Close Tab"
        } else {
            "Unload Tab"
        };
        menu.append(&item(&app, format!("ctx-close:{id}"), close_label)?)?;
        Ok(menu)
    };
    popup(&app, build())
}

/// Right-click menu for a space in the switcher.
#[tauri::command]
pub async fn space_context_menu(app: AppHandle, id: u32) -> Result<(), String> {
    let info = browser::space_menu_info(&app, id).ok_or("no such space")?;
    let build = || -> tauri::Result<Menu<Wry>> {
        let menu = Menu::new(&app)?;
        menu.append(&item(
            &app,
            format!("ctx-rename-space:{id}"),
            "Rename Space…",
        )?)?;
        menu.append(&item(&app, format!("ctx-space-icon:{id}"), "Change Icon…")?)?;
        let colors = Submenu::new(&app, "Color", true)?;
        for option in SPACE_COLORS {
            let label = format!("{}{}", option[..1].to_uppercase(), &option[1..]);
            colors.append(&CheckMenuItem::with_id(
                &app,
                format!("ctx-space-color:{id}:{option}"),
                label,
                true,
                option == info.color,
                None::<&str>,
            )?)?;
        }
        menu.append(&colors)?;
        menu.append(&profile_menu(&app, id, &info)?)?;
        menu.append(&PredefinedMenuItem::separator(&app)?)?;
        menu.append(&MenuItem::with_id(
            &app,
            format!("ctx-delete-space:{id}"),
            "Delete Space",
            info.deletable,
            None::<&str>,
        )?)?;
        Ok(menu)
    };
    popup(&app, build())
}

/// "Profile" submenu: the main profile, each separate one, and a new one. The check marks the space's current one.
fn profile_menu(
    app: &AppHandle,
    id: u32,
    info: &browser::SpaceMenuInfo,
) -> tauri::Result<Submenu<Wry>> {
    let submenu = Submenu::new(app, "Profile", true)?;
    for group in &info.groups {
        let id = format!("ctx-space-profile:{id}:{}", group.choice);
        let checked = group.profile == info.profile;
        submenu.append(&CheckMenuItem::with_id(
            app,
            id,
            &group.name,
            true,
            checked,
            None::<&str>,
        )?)?;
    }
    submenu.append(&PredefinedMenuItem::separator(app)?)?;
    submenu.append(&item(
        app,
        format!("ctx-space-profile:{id}:new"),
        "New Profile (signed out)",
    )?)?;
    Ok(submenu)
}

/// Right-click menu for a pinned folder.
#[tauri::command]
pub async fn folder_context_menu(app: AppHandle, id: u32) -> Result<(), String> {
    let build = || -> tauri::Result<Menu<Wry>> {
        let menu = Menu::new(&app)?;
        menu.append(&item(
            &app,
            format!("ctx-rename-folder:{id}"),
            "Rename Folder…",
        )?)?;
        menu.append(&item(
            &app,
            format!("ctx-delete-folder:{id}"),
            "Delete Folder (keep tabs)",
        )?)?;
        Ok(menu)
    };
    popup(&app, build())
}

fn run_context_action(app: &AppHandle, id: &str) -> tauri::Result<()> {
    let mut parts = id.split(':');
    let action = parts.next().unwrap_or_default();
    let Some(target) = parts.next().and_then(|n| n.parse::<u32>().ok()) else {
        return Ok(());
    };
    let arg = parts.next();
    match action {
        // Tabs
        "ctx-favorite" => browser::move_tab_to(app, target, Zone::Favorite, None, None),
        "ctx-pin" => browser::move_tab_to(app, target, Zone::Pinned, None, None),
        "ctx-today" => browser::move_tab_to(app, target, Zone::Today, None, None),
        "ctx-move-folder" => {
            let folder = arg.and_then(|f| f.parse().ok());
            browser::move_tab_to(app, target, Zone::Pinned, folder, None);
        }
        "ctx-new-folder" => {
            if let Some(folder) = browser::new_folder(app) {
                browser::move_tab_to(app, target, Zone::Pinned, Some(folder), None);
                browser::request_rename(app, "folder", folder)?;
            }
        }
        "ctx-duplicate" => browser::duplicate_tab(app, target)?,
        "ctx-split" => browser::split_with(app, target)?,
        "ctx-unsplit" => browser::end_split(app, target)?,
        #[cfg(target_os = "macos")]
        "ctx-copy-link" => {
            if let Some(info) = browser::tab_menu_info(app, target) {
                crate::native::copy_to_clipboard(app, info.url);
            }
        }
        "ctx-close" => browser::close_tab_by_id(app, target)?,
        // Spaces
        "ctx-rename-space" => browser::request_rename(app, "space", target)?,
        "ctx-rename-tab" => browser::request_rename(app, "tab", target)?,
        "ctx-space-icon" => browser::request_icon_picker(app, target)?,
        "ctx-space-color" => browser::set_space_color(app, target, arg.unwrap_or_default()),
        "ctx-space-profile" => {
            if let Some(choice) = arg.and_then(browser::ProfileChoice::parse) {
                browser::set_space_profile(app, target, choice)?;
            }
        }
        "ctx-delete-space" => browser::delete_space(app, target)?,
        // Folders
        "ctx-rename-folder" => browser::request_rename(app, "folder", target)?,
        "ctx-delete-folder" => browser::delete_folder(app, target),
        _ => {}
    }
    Ok(())
}
