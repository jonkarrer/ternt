mod browser;
#[cfg(all(debug_assertions, target_os = "macos"))]
mod debug;
mod downloads;
mod group;
mod history;
mod icons;
mod little;
mod menu;
mod model;
#[cfg(target_os = "macos")]
mod native;
mod palette;
mod panes;
mod persist;
mod prefs;
mod pty;
mod retired;
mod routing;
mod session;
mod settings;
mod unload;
mod updater;
mod welcome;

use browser::Browser;

/// Whether webview `label` is part of Ternt's own UI (the list in
/// `capabilities/default.json`), not a view showing a web page (`tab-*`,
/// `popup-*`, `little-*-page`).
fn is_ui_webview(label: &str) -> bool {
    matches!(label, "ui" | "peek" | "palette" | "term" | "settings")
        || (label.starts_with(little::PREFIX) && label.ends_with("-bar"))
}

/// Ternt's commands, for its own UI only. Capabilities gate plugins'
/// commands by webview but not an app's own, and what keeps a web page from
/// calling these (`new_terminal` runs a command in a shell) was only that
/// Tauri's bridge script is taken out of page views after they're made
/// (`native::prepare_page`). A page that got hold of the bridge anyway is
/// refused here.
fn commands(
    handler: impl Fn(tauri::ipc::Invoke) -> bool + Send + Sync + 'static,
) -> impl Fn(tauri::ipc::Invoke) -> bool + Send + Sync + 'static {
    move |invoke| {
        if is_ui_webview(invoke.message.webview_ref().label()) {
            return handler(invoke);
        }
        invoke.resolver.reject("web pages can't call Ternt");
        true
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    #[cfg(all(debug_assertions, target_os = "macos"))]
    debug::load_env_from_args();
    #[cfg(target_os = "macos")]
    native::plain_typing();
    let builder = tauri::Builder::default();
    // Test runs launch the app over and over; don't pull it in front of
    // whatever the user is working in each time.
    #[cfg(all(debug_assertions, target_os = "macos"))]
    let builder = builder.activate_ignoring_other_apps(std::env::var_os("TERNT_TEST").is_none());
    builder
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .manage(Browser::default())
        .manage(palette::Palette::default())
        .manage(pty::Terminals::default())
        .manage(history::Store::default())
        .manage(updater::Updates::default())
        .manage(prefs::Store::default())
        .manage(little::Littles::default())
        .manage(icons::Icons::default())
        .manage(unload::Seen::default())
        .manage(downloads::Downloads::default())
        .register_asynchronous_uri_scheme_protocol(welcome::SCHEME, welcome::respond)
        .setup(|app| {
            browser::create_main_window(app.handle())?;
            app.set_menu(menu::build(app.handle())?)?;
            #[cfg(target_os = "macos")]
            native::fix_zoom_menu();
            history::load(app.handle());
            prefs::load(app.handle());
            downloads::load(app.handle());
            updater::start(app.handle());
            retired::clean(app.handle());
            unload::start(app.handle());

            // Restore the last session, then open any `ternt <url>...` args.
            // No session at all means a first launch: show the welcome page.
            // A session with no tabs (or one that couldn't be read) just
            // opens the command bar.
            let loaded = session::load(app.handle());
            let first_launch = matches!(loaded, persist::Loaded::Missing);
            let saved = match loaded {
                persist::Loaded::Read(saved) => Some(saved),
                _ => None,
            };
            let urls: Vec<_> = std::env::args()
                .skip(1)
                .filter_map(|arg| tauri::Url::parse(&arg).ok())
                .collect();
            if urls.is_empty() && !first_launch && saved.as_ref().is_none_or(|s| s.tabs.is_empty())
            {
                palette::open(app.handle(), palette::Mode::NewTab)?;
            }
            let handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                if let Some(Err(err)) = saved.map(|saved| browser::restore(&handle, saved)) {
                    eprintln!("failed to restore session: {err}");
                }
                browser::mark_restored();
                // Profiles deleted while something still had them open.
                let sweep = handle.clone();
                std::thread::spawn(move || browser::finish_removing_profiles(&sweep));
                // Welcome first, so a URL given on the command line ends up active.
                if first_launch && let Err(err) = welcome::open(&handle) {
                    eprintln!("failed to open the welcome page: {err}");
                }
                for url in urls {
                    if let Err(err) = browser::open_tab(&handle, url) {
                        eprintln!("failed to open tab: {err}");
                    }
                }
            });
            Ok(())
        })
        .on_menu_event(menu::handle)
        .invoke_handler(commands(tauri::generate_handler![
            browser::get_state,
            browser::new_tab,
            browser::new_terminal,
            browser::close_tab,
            browser::remove_tab,
            browser::activate_tab,
            browser::explore_preview,
            browser::explore_end,
            browser::move_tab,
            browser::create_space,
            browser::activate_space,
            browser::rename_space,
            browser::remove_space,
            browser::space_color,
            browser::space_profile,
            browser::space_icon,
            icons::site_icon,
            browser::rename_profile,
            browser::split_view,
            browser::set_group_ratio,
            browser::show_group,
            browser::rename_group,
            browser::ungroup,
            browser::preview_group_drop,
            browser::drop_on_content,
            browser::reopen_closed,
            browser::clear_profile_history,
            browser::create_folder,
            browser::rename_folder,
            browser::set_folder_open,
            browser::move_folder,
            browser::remove_folder,
            browser::set_tab_title,
            browser::rename_tab,
            browser::focus_pane,
            browser::set_pane_ratio,
            browser::navigate,
            browser::go_back,
            browser::go_forward,
            browser::reload,
            browser::set_sidebar_width,
            browser::peek_sidebar,
            menu::menu_action,
            menu::tab_context_menu,
            menu::space_context_menu,
            menu::folder_context_menu,
            palette::palette_request,
            palette::open_palette,
            palette::close_palette,
            pty::pty_spawn,
            pty::pty_write,
            pty::pty_resize,
            pty::pty_ack,
            pty::pty_copy,
            history::history_search,
            updater::update_status,
            updater::check_for_updates,
            updater::install_update,
            updater::app_version,
            downloads::downloads,
            downloads::open_download,
            downloads::reveal_download,
            downloads::cancel_download,
            downloads::clear_downloads,
            settings::reveal_data_dir,
            settings::default_browser,
            settings::make_default_browser,
            prefs::get_prefs,
            prefs::set_prefs,
            routing::route_link,
            routing::check_link_rule,
            little::little_state,
            little::little_open_in_ternt,
            #[cfg(all(debug_assertions, target_os = "macos"))]
            debug::debug_ready,
            #[cfg(all(debug_assertions, target_os = "macos"))]
            debug::debug_other_app_links,
            #[cfg(all(debug_assertions, target_os = "macos"))]
            debug::debug_downloads,
            #[cfg(all(debug_assertions, target_os = "macos"))]
            debug::debug_opened,
            #[cfg(all(debug_assertions, target_os = "macos"))]
            debug::debug_menu,
            #[cfg(all(debug_assertions, target_os = "macos"))]
            debug::debug_menu_chosen,
            #[cfg(all(debug_assertions, target_os = "macos"))]
            debug::debug_log,
            #[cfg(all(debug_assertions, target_os = "macos"))]
            debug::debug_eval,
            #[cfg(all(debug_assertions, target_os = "macos"))]
            debug::debug_resize,
            #[cfg(all(debug_assertions, target_os = "macos"))]
            debug::debug_screenshot,
            #[cfg(all(debug_assertions, target_os = "macos"))]
            debug::debug_allow_popups,
            #[cfg(all(debug_assertions, target_os = "macos"))]
            debug::debug_mock_media,
            #[cfg(all(debug_assertions, target_os = "macos"))]
            debug::debug_windows,
            #[cfg(all(debug_assertions, target_os = "macos"))]
            debug::debug_set,
            #[cfg(all(debug_assertions, target_os = "macos"))]
            debug::debug_get,
            #[cfg(all(debug_assertions, target_os = "macos"))]
            debug::debug_quit,
            #[cfg(all(debug_assertions, target_os = "macos"))]
            debug::debug_bench_snapshot,
            #[cfg(all(debug_assertions, target_os = "macos"))]
            debug::debug_clipboard,
            #[cfg(all(debug_assertions, target_os = "macos"))]
            debug::debug_focused,
            #[cfg(all(debug_assertions, target_os = "macos"))]
            debug::debug_view,
            #[cfg(all(debug_assertions, target_os = "macos"))]
            debug::debug_focus,
            #[cfg(all(debug_assertions, target_os = "macos"))]
            debug::debug_click,
            #[cfg(all(debug_assertions, target_os = "macos"))]
            debug::debug_takes_mouse,
            #[cfg(all(debug_assertions, target_os = "macos"))]
            debug::debug_observer_event,
            #[cfg(all(debug_assertions, target_os = "macos"))]
            debug::debug_screen_time_guarded,
            #[cfg(all(debug_assertions, target_os = "macos"))]
            debug::debug_answer_dialog,
            #[cfg(all(debug_assertions, target_os = "macos"))]
            debug::debug_send_action,
            #[cfg(all(debug_assertions, target_os = "macos"))]
            debug::debug_ctrl_key,
            #[cfg(all(debug_assertions, target_os = "macos"))]
            debug::debug_open_external,
        ]))
        .build(tauri::generate_context!())
        .expect("error while building tauri application")
        .run(|app, event| {
            match event {
                // Saves are debounced; make sure the last change lands.
                tauri::RunEvent::Exit => {
                    session::save_now(app);
                    history::save_now(app);
                    updater::install_on_exit(app);
                }
                // Links from other apps (Ternt as the default browser).
                #[cfg(target_os = "macos")]
                tauri::RunEvent::Opened { urls } => {
                    let app = app.clone();
                    std::thread::spawn(move || {
                        for url in urls {
                            if let Err(err) = little::open_external(&app, url) {
                                eprintln!("failed to open a link: {err}");
                            }
                        }
                    });
                }
                _ => {}
            }
        });
}

#[cfg(test)]
mod tests {
    use super::is_ui_webview;

    #[test]
    fn only_ternts_own_views_call_commands() {
        for ui in ["ui", "peek", "palette", "term", "settings", "little-3-bar"] {
            assert!(is_ui_webview(ui), "{ui}");
        }
        for page in ["tab-1", "popup-2", "little-3-page", "little-3", "main", ""] {
            assert!(!is_ui_webview(page), "{page}");
        }
    }
}
