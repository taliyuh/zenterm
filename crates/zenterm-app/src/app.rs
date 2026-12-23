use crate::history::{HistoryStore, SharedHistory};
use crate::session_store::{clear_session, load_session, save_session, SavedSession, SavedWindow};
use crate::settings::open_settings_window;
use crate::window::{SpawnWindowSource, ZenWindow};
use gtk4::glib;
use gtk4::prelude::*;
use libadwaita as adw;
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use zenterm_config::{default_config_path, ColorScheme, Config, ConfigManager, ConfigWatcher};

thread_local! {
    /// Applies pending config reloads; invoked on the main loop by the watcher.
    static CONFIG_HANDLER: RefCell<Option<Box<dyn FnMut()>>> = const { RefCell::new(None) };
}

const BASE_CSS: &str = include_str!("../resources/style.css");
const DARK_CSS: &str = include_str!("../resources/style-dark.css");

pub fn run() -> glib::ExitCode {
    let standalone = std::env::args().any(|a| a == "--standalone")
        || std::env::var_os("ZENTERM_SELF_TEST").is_some()
        || std::env::var_os("ZENTERM_SELF_TEST_PNG").is_some();

    let mut flags = gtk4::gio::ApplicationFlags::HANDLES_COMMAND_LINE;
    if standalone {
        flags |= gtk4::gio::ApplicationFlags::NON_UNIQUE;
    }

    let app = adw::Application::builder()
        .application_id("dev.zenterm.Terminal")
        .flags(flags)
        .build();

    let cfg_path = default_config_path();
    let cfg_mgr = Arc::new(Mutex::new(ConfigManager::load_or_default(&cfg_path)));
    let initial_cfg = cfg_mgr.lock().unwrap().config().clone();

    let windows: Rc<RefCell<Vec<Rc<ZenWindow>>>> = Rc::new(RefCell::new(Vec::new()));
    let dark_provider_cell: Rc<RefCell<Option<gtk4::CssProvider>>> = Rc::new(RefCell::new(None));
    let last_saved_toml: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));
    let history: SharedHistory = Rc::new(RefCell::new(HistoryStore::new(standalone)));
    // Read it once the window is up, so that the first key press doesn't wait.
    let history_preload = Rc::clone(&history);
    glib::timeout_add_local_once(std::time::Duration::from_millis(500), move || {
        history_preload.borrow_mut().ensure_loaded();
    });

    let windows_startup = Rc::clone(&windows);
    let cfg_startup = Arc::clone(&cfg_mgr);
    let initial_cfg_startup = initial_cfg.clone();
    let dark_cell_startup = Rc::clone(&dark_provider_cell);
    let last_saved_startup = Rc::clone(&last_saved_toml);

    app.connect_startup(move |app| {
        let base_p = gtk4::CssProvider::new();
        let dark_p = gtk4::CssProvider::new();
        base_p.load_from_string(BASE_CSS);
        dark_p.load_from_string(DARK_CSS);
        *dark_cell_startup.borrow_mut() = Some(dark_p.clone());

        if let Some(display) = gtk4::gdk::Display::default() {
            gtk4::style_context_add_provider_for_display(
                &display,
                &base_p,
                gtk4::STYLE_PROVIDER_PRIORITY_APPLICATION,
            );
        }

        apply_color_scheme_to_adw(&initial_cfg_startup);
        sync_dark_css(&dark_p);
        register_app_accels(app);

        let restore_action = gtk4::gio::SimpleAction::new_stateful(
            "restore-session",
            None,
            &initial_cfg_startup.tabs.restore_session.to_variant(),
        );
        let cfg_mgr_act = Arc::clone(&cfg_startup);
        let windows_act = Rc::clone(&windows_startup);
        let last_saved_act = Rc::clone(&last_saved_startup);
        restore_action.connect_change_state(move |action, state| {
            let Some(enabled) = state.and_then(|v| v.get::<bool>()) else {
                return;
            };
            action.set_state(&enabled.to_variant());
            let updated_cfg = {
                let mut mgr = cfg_mgr_act.lock().unwrap();
                let _ = mgr.set_toml_value(&["tabs", "restore_session"], toml_edit::value(enabled));
                mgr.config().clone()
            };
            let is_dark = adw::StyleManager::default().is_dark();
            for w in windows_act.borrow().iter() {
                w.apply_config_and_theme(updated_cfg.clone(), is_dark);
            }
            if enabled {
                persist_windows(
                    &windows_act.borrow(),
                    &updated_cfg,
                    standalone,
                    &last_saved_act,
                );
                if let Some(w) = windows_act.borrow().first() {
                    w.show_hud("Save tabs between sessions: On".to_string());
                }
            } else {
                clear_session();
                *last_saved_act.borrow_mut() = None;
                if let Some(w) = windows_act.borrow().first() {
                    w.show_hud("Save tabs between sessions: Off".to_string());
                }
            }
        });
        app.add_action(&restore_action);

        let style_mgr = adw::StyleManager::default();
        let windows_theme = Rc::clone(&windows_startup);
        let dark_p_theme = dark_p.clone();
        let cfg_mgr_theme = Arc::clone(&cfg_startup);

        style_mgr.connect_dark_notify(move |sm| {
            sync_dark_css(&dark_p_theme);
            let is_dark = sm.is_dark();
            let current_cfg = cfg_mgr_theme.lock().unwrap().config().clone();
            for w in windows_theme.borrow().iter() {
                w.apply_config_and_theme(current_cfg.clone(), is_dark);
            }
        });
    });

    let cfg_mgr_cmd = Arc::clone(&cfg_mgr);
    let windows_cmd = Rc::clone(&windows);
    let dark_cell_cmd = Rc::clone(&dark_provider_cell);
    let last_saved_cmd = Rc::clone(&last_saved_toml);
    let history_cmd = Rc::clone(&history);

    app.connect_command_line(move |app, cmdline| {
        let args: Vec<String> = cmdline
            .arguments()
            .into_iter()
            .map(|s| s.to_string_lossy().into_owned())
            .collect();
        let (cwd, exec_cmd) = parse_cli_args(&args);

        let cfg = cfg_mgr_cmd.lock().unwrap().config().clone();
        let is_dark = adw::StyleManager::default().is_dark();
        let should_restore = windows_cmd.borrow().is_empty()
            && !standalone
            && cwd.is_none()
            && exec_cmd.is_none()
            && cfg.tabs.restore_session;
        if should_restore {
            if let Some(saved) = load_session() {
                if restore_saved_session(
                    app,
                    &saved,
                    cfg.clone(),
                    is_dark,
                    Rc::clone(&windows_cmd),
                    Arc::clone(&cfg_mgr_cmd),
                    Rc::clone(&dark_cell_cmd),
                    Rc::clone(&last_saved_cmd),
                    Rc::clone(&history_cmd),
                    standalone,
                ) {
                    return 0.into();
                }
            }
        }

        let zw = create_window(
            app,
            cfg,
            is_dark,
            Rc::clone(&windows_cmd),
            Arc::clone(&cfg_mgr_cmd),
            Rc::clone(&dark_cell_cmd),
            Rc::clone(&last_saved_cmd),
            Rc::clone(&history_cmd),
            standalone,
        );
        zw.spawn_tab(cwd, exec_cmd);
        // Benchmark hook: open extra tabs at startup (ZENTERM_BENCH_TABS=N).
        if let Some(n) = std::env::var("ZENTERM_BENCH_TABS").ok().and_then(|v| v.parse::<usize>().ok()) {
            for _ in 1..n {
                zw.spawn_tab(None, None);
            }
        }
        zw.window.present();
        let zw_focus = zw.clone();
        glib::idle_add_local_once(move || {
            zw_focus.focus_active_pane();
        });
        maybe_schedule_self_test(zw);
        0.into()
    });

    let cfg_mgr_act = Arc::clone(&cfg_mgr);
    let windows_act = Rc::clone(&windows);
    let dark_cell_act = Rc::clone(&dark_provider_cell);
    let last_saved_act = Rc::clone(&last_saved_toml);
    let history_act = Rc::clone(&history);
    app.connect_activate(move |app| {
        let cfg = cfg_mgr_act.lock().unwrap().config().clone();
        let is_dark = adw::StyleManager::default().is_dark();
        let should_restore =
            windows_act.borrow().is_empty() && !standalone && cfg.tabs.restore_session;
        if should_restore {
            if let Some(saved) = load_session() {
                if restore_saved_session(
                    app,
                    &saved,
                    cfg.clone(),
                    is_dark,
                    Rc::clone(&windows_act),
                    Arc::clone(&cfg_mgr_act),
                    Rc::clone(&dark_cell_act),
                    Rc::clone(&last_saved_act),
                    Rc::clone(&history_act),
                    standalone,
                ) {
                    return;
                }
            }
        }

        let zw = create_window(
            app,
            cfg,
            is_dark,
            Rc::clone(&windows_act),
            Arc::clone(&cfg_mgr_act),
            Rc::clone(&dark_cell_act),
            Rc::clone(&last_saved_act),
            Rc::clone(&history_act),
            standalone,
        );
        zw.spawn_tab(None, None);
        zw.window.present();
        let zw_focus = zw.clone();
        glib::idle_add_local_once(move || {
            zw_focus.focus_active_pane();
        });
        maybe_schedule_self_test(zw);
    });

    // Live theme + config watcher
    let (tx_cfg, rx_cfg) = std::sync::mpsc::sync_channel::<Result<Config, String>>(4);
    let _watcher = ConfigWatcher::watch(Arc::clone(&cfg_mgr), move |res| {
        let mapped = res.map_err(|e| match e.line {
            Some(l) => format!("Config error · line {l}"),
            None => format!("Config error · {}", e.message),
        });
        let _ = tx_cfg.try_send(mapped);
        // Wake the main loop only when the config actually changed (no polling).
        glib::MainContext::default().invoke(|| {
            CONFIG_HANDLER.with(|h| {
                if let Some(handler) = h.borrow_mut().as_mut() {
                    handler();
                }
            });
        });
    })
    .ok();

    let app_watch = app.clone();
    let windows_watch = Rc::clone(&windows);
    let dark_cell_watch = Rc::clone(&dark_provider_cell);
    let last_saved_watch = Rc::clone(&last_saved_toml);
    let config_handler = move || {
        while let Ok(res) = rx_cfg.try_recv() {
            match res {
                Ok(new_cfg) => {
                    apply_color_scheme_to_adw(&new_cfg);
                    if let Some(dp) = dark_cell_watch.borrow().as_ref() {
                        sync_dark_css(dp);
                    }
                    sync_restore_action_state(&app_watch, new_cfg.tabs.restore_session);
                    if !new_cfg.tabs.restore_session {
                        clear_session();
                        *last_saved_watch.borrow_mut() = None;
                    }
                    let is_dark = adw::StyleManager::default().is_dark();
                    for w in windows_watch.borrow().iter() {
                        w.set_config_error_pill(None);
                        w.apply_config_and_theme(new_cfg.clone(), is_dark);
                    }
                }
                Err(err_pill) => {
                    for w in windows_watch.borrow().iter() {
                        w.set_config_error_pill(Some(err_pill.clone()));
                    }
                }
            }
        }
    };
    CONFIG_HANDLER.with(|h| *h.borrow_mut() = Some(Box::new(config_handler)));

    if !standalone {
        let windows_periodic = Rc::clone(&windows);
        let cfg_periodic = Arc::clone(&cfg_mgr);
        let last_saved_periodic = Rc::clone(&last_saved_toml);
        glib::timeout_add_local(std::time::Duration::from_secs(15), move || {
            let cfg = cfg_periodic.lock().unwrap().config().clone();
            persist_windows(
                &windows_periodic.borrow(),
                &cfg,
                standalone,
                &last_saved_periodic,
            );
            glib::ControlFlow::Continue
        });
    }

    app.run()
}

fn sync_restore_action_state(app: &adw::Application, enabled: bool) {
    if let Some(act) = app.lookup_action("restore-session") {
        if let Ok(simple) = act.downcast::<gtk4::gio::SimpleAction>() {
            if simple.state().and_then(|v| v.get::<bool>()) != Some(enabled) {
                simple.set_state(&enabled.to_variant());
            }
        }
    }
}

fn persist_windows(
    windows: &[Rc<ZenWindow>],
    cfg: &Config,
    standalone: bool,
    last_saved_toml: &Rc<RefCell<Option<String>>>,
) {
    if standalone || !cfg.tabs.restore_session {
        return;
    }
    let saved_windows: Vec<SavedWindow> = windows
        .iter()
        .map(|w| w.snapshot_window())
        .filter(|w| !w.tabs.is_empty())
        .collect();
    if saved_windows.is_empty() {
        return;
    }
    let session = SavedSession {
        windows: saved_windows,
    };
    if let Ok(serialized) = toml::to_string_pretty(&session) {
        let mut cache = last_saved_toml.borrow_mut();
        if cache.as_deref() == Some(serialized.as_str()) {
            return;
        }
        if save_session(&session).is_ok() {
            *cache = Some(serialized);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn restore_saved_session(
    app: &adw::Application,
    saved: &SavedSession,
    config: Config,
    is_dark: bool,
    windows: Rc<RefCell<Vec<Rc<ZenWindow>>>>,
    cfg_mgr: Arc<Mutex<ConfigManager>>,
    dark_provider_cell: Rc<RefCell<Option<gtk4::CssProvider>>>,
    last_saved_toml: Rc<RefCell<Option<String>>>,
    history: SharedHistory,
    standalone: bool,
) -> bool {
    let mut restored_any = false;
    for saved_win in &saved.windows {
        if saved_win.tabs.is_empty() {
            continue;
        }
        let zw = create_window(
            app,
            config.clone(),
            is_dark,
            Rc::clone(&windows),
            Arc::clone(&cfg_mgr),
            Rc::clone(&dark_provider_cell),
            Rc::clone(&last_saved_toml),
            Rc::clone(&history),
            standalone,
        );
        zw.window
            .set_default_size(saved_win.width.max(600), saved_win.height.max(400));

        for saved_tab in &saved_win.tabs {
            zw.restore_tab(saved_tab);
        }
        let n = zw.tab_view.n_pages();
        if n == 0 {
            zw.window.close();
            continue;
        }
        let idx = saved_win.active_tab.min((n - 1) as usize) as i32;
        let page = zw.tab_view.nth_page(idx);
        zw.tab_view.set_selected_page(&page);
        zw.window.present();
        let zw_focus = zw.clone();
        glib::idle_add_local_once(move || {
            zw_focus.focus_active_pane();
        });
        restored_any = true;
    }
    restored_any
}

#[allow(clippy::too_many_arguments)]
fn create_window(
    app: &adw::Application,
    config: Config,
    is_dark: bool,
    windows: Rc<RefCell<Vec<Rc<ZenWindow>>>>,
    cfg_mgr: Arc<Mutex<ConfigManager>>,
    dark_provider_cell: Rc<RefCell<Option<gtk4::CssProvider>>>,
    last_saved_toml: Rc<RefCell<Option<String>>>,
    history: SharedHistory,
    standalone: bool,
) -> Rc<ZenWindow> {
    let app_clone = app.clone();
    let windows_cb = Rc::clone(&windows);
    let cfg_mgr_cb = Arc::clone(&cfg_mgr);
    let dark_cb = Rc::clone(&dark_provider_cell);
    let last_saved_cb = Rc::clone(&last_saved_toml);
    let history_cb = Rc::clone(&history);

    let app_set = app.clone();
    let windows_set = Rc::clone(&windows);
    let cfg_mgr_set = Arc::clone(&cfg_mgr);
    let dark_set = Rc::clone(&dark_provider_cell);
    let last_saved_set = Rc::clone(&last_saved_toml);

    let zw = ZenWindow::new(
        app,
        config,
        is_dark,
        history,
        move |source, w, h| {
            let dark = adw::StyleManager::default().is_dark();
            let latest = cfg_mgr_cb.lock().unwrap().config().clone();
            let new_zw = create_window(
                &app_clone,
                latest,
                dark,
                Rc::clone(&windows_cb),
                Arc::clone(&cfg_mgr_cb),
                Rc::clone(&dark_cb),
                Rc::clone(&last_saved_cb),
                Rc::clone(&history_cb),
                standalone,
            );
            new_zw.window.set_default_size(w.max(600), h.max(400));
            match source {
                SpawnWindowSource::TransferTab {
                    source_view,
                    page,
                    tree,
                } => {
                    source_view.transfer_page(&page, &new_zw.tab_view, 0);
                    new_zw.adopt_tree_page(&page, tree);
                    new_zw.tab_view.set_selected_page(&page);
                }
                SpawnWindowSource::Tree(tree) => {
                    new_zw.spawn_tab_from_tree(tree, Some(0));
                }
            }
            new_zw.window.present();
            let zw_focus = new_zw.clone();
            glib::idle_add_local_once(move || {
                zw_focus.focus_active_pane();
            });
        },
        move |parent_win| {
            let app_upd = app_set.clone();
            let windows_upd = Rc::clone(&windows_set);
            let dark_upd = Rc::clone(&dark_set);
            let last_saved_upd = Rc::clone(&last_saved_set);
            let windows_ed = Rc::clone(&windows_set);
            let mgr_ed = Arc::clone(&cfg_mgr_set);
            let _ = open_settings_window(
                Some(&parent_win),
                Arc::clone(&cfg_mgr_set),
                move |new_cfg| {
                    apply_color_scheme_to_adw(&new_cfg);
                    if let Some(dp) = dark_upd.borrow().as_ref() {
                        sync_dark_css(dp);
                    }
                    sync_restore_action_state(&app_upd, new_cfg.tabs.restore_session);
                    if new_cfg.tabs.restore_session {
                        persist_windows(
                            &windows_upd.borrow(),
                            &new_cfg,
                            standalone,
                            &last_saved_upd,
                        );
                    } else {
                        clear_session();
                        *last_saved_upd.borrow_mut() = None;
                    }
                    let is_dark = adw::StyleManager::default().is_dark();
                    for w in windows_upd.borrow().iter() {
                        w.set_config_error_pill(None);
                        w.apply_config_and_theme(new_cfg.clone(), is_dark);
                    }
                },
                move |cfg_path| {
                    let _ = mgr_ed.lock().unwrap().ensure_default_file();
                    let editor = std::env::var("EDITOR")
                        .ok()
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| "nano".to_string());
                    if let Some(w) = windows_ed.borrow().first().cloned() {
                        w.spawn_tab(
                            None,
                            Some((
                                PathBuf::from(editor),
                                vec![cfg_path.to_string_lossy().into_owned()],
                            )),
                        );
                        w.window.present();
                    }
                },
            );
        },
    );

    let windows_rm = Rc::clone(&windows);
    let win_weak = zw.window.downgrade();
    let cfg_close = Arc::clone(&cfg_mgr);
    let last_saved_close = Rc::clone(&last_saved_toml);
    zw.window.connect_close_request(move |_| {
        let cfg = cfg_close.lock().unwrap().config().clone();
        persist_windows(&windows_rm.borrow(), &cfg, standalone, &last_saved_close);
        if let Some(target) = win_weak.upgrade() {
            let closing: Vec<Rc<ZenWindow>> = windows_rm
                .borrow_mut()
                .extract_if(.., |w| w.window == target)
                .collect();
            // Once the window is gone: a pane torn down while it still has the
            // focus on screen stays referenced by the window.
            glib::idle_add_local_once(move || {
                for w in closing {
                    w.shutdown();
                }
            });
        }
        glib::Propagation::Proceed
    });

    windows.borrow_mut().push(zw.clone());
    zw
}

fn apply_color_scheme_to_adw(cfg: &Config) {
    let sm = adw::StyleManager::default();
    let scheme = match cfg.appearance.color_scheme {
        ColorScheme::System => adw::ColorScheme::Default,
        ColorScheme::Dark => adw::ColorScheme::ForceDark,
        ColorScheme::Light => adw::ColorScheme::ForceLight,
    };
    sm.set_color_scheme(scheme);
}

fn sync_dark_css(dark_provider: &gtk4::CssProvider) {
    let Some(display) = gtk4::gdk::Display::default() else {
        return;
    };
    let is_dark = adw::StyleManager::default().is_dark();
    if is_dark {
        gtk4::style_context_add_provider_for_display(
            &display,
            dark_provider,
            gtk4::STYLE_PROVIDER_PRIORITY_APPLICATION + 1,
        );
    } else {
        gtk4::style_context_remove_provider_for_display(&display, dark_provider);
    }
}

fn register_app_accels(app: &adw::Application) {
    app.set_accels_for_action("win.new-tab", &["<Ctrl><Shift>t"]);
    app.set_accels_for_action("win.new-window", &["<Ctrl><Shift>n"]);
    app.set_accels_for_action("win.close-tab", &["<Ctrl><Shift>w"]);
    app.set_accels_for_action("win.split-horizontal", &["<Ctrl><Shift>e"]);
    app.set_accels_for_action("win.split-vertical", &["<Ctrl><Shift>o"]);
    app.set_accels_for_action("win.toggle-zoom", &["<Ctrl><Shift>z"]);
    app.set_accels_for_action("win.focus-left", &["<Alt>Left"]);
    app.set_accels_for_action("win.focus-right", &["<Alt>Right"]);
    app.set_accels_for_action("win.focus-up", &["<Alt>Up"]);
    app.set_accels_for_action("win.focus-down", &["<Alt>Down"]);
    app.set_accels_for_action("win.resize-left", &["<Ctrl><Alt>Left"]);
    app.set_accels_for_action("win.resize-right", &["<Ctrl><Alt>Right"]);
    app.set_accels_for_action("win.resize-up", &["<Ctrl><Alt>Up"]);
    app.set_accels_for_action("win.resize-down", &["<Ctrl><Alt>Down"]);
    app.set_accels_for_action("win.swap-left", &["<Alt><Shift>Left"]);
    app.set_accels_for_action("win.swap-right", &["<Alt><Shift>Right"]);
    app.set_accels_for_action("win.swap-up", &["<Alt><Shift>Up"]);
    app.set_accels_for_action("win.swap-down", &["<Alt><Shift>Down"]);
    app.set_accels_for_action("win.break-pane-to-tab", &["<Ctrl><Shift>b"]);
    app.set_accels_for_action("win.join-tab-picker", &["<Ctrl><Shift>j"]);
    app.set_accels_for_action("win.tile-selected-tabs", &["<Ctrl><Shift>g"]);
    app.set_accels_for_action("win.equalize-splits", &["<Ctrl><Shift>equal", "<Ctrl><Shift>plus"]);
    app.set_accels_for_action("win.rotate-split", &["<Ctrl><Shift>k"]);
    app.set_accels_for_action("win.cycle-layout", &["<Ctrl><Shift>l"]);
    app.set_accels_for_action("win.toggle-broadcast", &["<Ctrl><Shift>i"]);
    app.set_accels_for_action("win.prev-prompt", &["<Ctrl><Shift>Up"]);
    app.set_accels_for_action("win.next-prompt", &["<Ctrl><Shift>Down"]);
    app.set_accels_for_action("win.command-palette", &["<Ctrl><Shift>p"]);
    app.set_accels_for_action("win.history-search", &["<Ctrl><Shift>r"]);
    app.set_accels_for_action("win.docker-picker", &["<Ctrl><Shift>d"]);
    app.set_accels_for_action("win.find", &["<Ctrl><Shift>f"]);
    app.set_accels_for_action("win.quick-select", &["<Ctrl><Shift>space"]);
    app.set_accels_for_action("win.copy", &["<Ctrl><Shift>c"]);
    app.set_accels_for_action("win.paste", &["<Ctrl><Shift>v"]);
    app.set_accels_for_action("win.copy-all", &["<Ctrl><Shift>a"]);
    app.set_accels_for_action("win.copy-last-output", &["<Ctrl><Shift>y"]);
    app.set_accels_for_action("win.prev-tab", &["<Ctrl>Page_Up"]);
    app.set_accels_for_action("win.next-tab", &["<Ctrl>Page_Down"]);
    app.set_accels_for_action("win.font-inc", &["<Ctrl>equal", "<Ctrl>plus"]);
    app.set_accels_for_action("win.font-dec", &["<Ctrl>minus"]);
    app.set_accels_for_action("win.font-reset", &["<Ctrl>0"]);
    app.set_accels_for_action("win.settings", &["<Ctrl>comma"]);

    for i in 1..=9 {
        let action = format!("win.tab-{i}");
        let accel = format!("<Ctrl>{i}");
        app.set_accels_for_action(&action, &[&accel]);
    }
}

fn parse_cli_args(args: &[String]) -> (Option<PathBuf>, Option<(PathBuf, Vec<String>)>) {
    let mut cwd = None;
    let mut exec_cmd = None;
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--working-directory" | "-d" => {
                if let Some(p) = args.get(i + 1) {
                    cwd = Some(PathBuf::from(p));
                    i += 2;
                    continue;
                }
            }
            "-e" | "--" => {
                if let Some(prog) = args.get(i + 1) {
                    let rest = args[i + 2..].to_vec();
                    exec_cmd = Some((PathBuf::from(prog), rest));
                    break;
                }
            }
            _ => {}
        }
        i += 1;
    }
    (cwd, exec_cmd)
}

fn maybe_schedule_self_test(zw: Rc<ZenWindow>) {
    let Ok(out_path) = std::env::var("ZENTERM_SELF_TEST_PNG") else {
        if std::env::var("ZENTERM_SELF_TEST").as_deref() != Ok("1") {
            return;
        }
        run_self_test(zw, None);
        return;
    };
    run_self_test(zw, Some(out_path));
}

fn run_self_test(zw: Rc<ZenWindow>, screenshot_path: Option<String>) {
    use gtk4::gsk;
    use gtk4::prelude::*;

    glib::timeout_add_local_once(std::time::Duration::from_millis(800), move || {
        let Some(pane) = zw.active_pane() else {
            eprintln!("SELF_TEST_FAIL: no active pane");
            std::process::exit(2);
        };
        let topbar_h = zw.topbar_height();
        let (has_focus, renderer_ok, fb_size, render_before, _) = pane.debug_stats();
        println!(
            "SELF_TEST_PRE topbar_height={topbar_h} has_focus={has_focus} renderer={renderer_ok} fb_size={fb_size:?} render_before={render_before}"
        );

        // Optional overrides, e.g. to exercise a slow command:
        // ZENTERM_SELF_TEST_INPUT='sleep 2; echo ZENTERM_TYPING_WORKS' ZENTERM_SELF_TEST_DELAY_MS=3000
        let input = std::env::var("ZENTERM_SELF_TEST_INPUT")
            .unwrap_or_else(|_| "echo ZENTERM_TYPING_WORKS".to_string());
        pane.send_text_as_keystrokes(&format!("{input}\r"));
        let delay_ms = std::env::var("ZENTERM_SELF_TEST_DELAY_MS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(600);

        let zw2 = zw.clone();
        let pane2 = pane.clone();
        glib::timeout_add_local_once(std::time::Duration::from_millis(delay_ms), move || {
            pane2.send_text_as_keystrokes("echo ZENTERM_TY");
            let zw3 = zw2.clone();
            let pane3 = pane2.clone();
            glib::timeout_add_local_once(std::time::Duration::from_millis(300), move || {
                let (has_focus2, renderer_ok2, fb_size2, render_after, scrollback) =
                    pane3.debug_stats();
                let ghost = pane3.current_ghost_text();
                let typed_present = scrollback.contains("ZENTERM_TYPING_WORKS");
                let ghost_ok = ghost.as_deref().is_some_and(|s| s.contains("PING_WORKS"));
                println!(
                    "SELF_TEST_POST topbar_height={} has_focus={has_focus2} renderer={renderer_ok2} fb_size={fb_size2:?} render_after={render_after} typed_present={typed_present} ghost_text={ghost:?}",
                    zw3.topbar_height()
                );

                if let Some(path) = screenshot_path {
                    let w = zw3.window.width().max(1) as f64;
                    let h = zw3.window.height().max(1) as f64;
                    let paintable = gtk4::WidgetPaintable::new(Some(&zw3.window));
                    let snap = gtk4::Snapshot::new();
                    paintable.snapshot(&snap, w, h);
                    if let Some(node) = snap.to_node() {
                        if let Some(renderer) = zw3.window.renderer() {
                            let rect = gtk4::graphene::Rect::new(0.0, 0.0, w as f32, h as f32);
                            let tex = renderer.render_texture(&node, Some(&rect));
                            let _ = tex.save_to_png(&path);
                            println!("SELF_TEST_PNG={path}");
                        }
                    }
                    let _ = gsk::Renderer::for_surface;
                }

                let ok = zw3.topbar_height() <= 42
                    && has_focus2
                    && renderer_ok2
                    && fb_size2.0 > 0
                    && fb_size2.1 > 0
                    && render_after > render_before
                    && typed_present
                    && ghost_ok;

                zw3.window.close();
                if ok {
                    println!("SELF_TEST_OK");
                    std::process::exit(0);
                } else {
                    eprintln!("SELF_TEST_FAIL scrollback={scrollback:?} ghost={ghost:?}");
                    std::process::exit(3);
                }
            });
        });
    });
}
