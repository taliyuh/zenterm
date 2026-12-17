use crate::overlays::{
    container_spawn_command, CommandPalette, DockerPicker, PaletteItem, PasteGuardSheet,
    QuickSelectState, SearchPill, UrlHoverPill,
};
use crate::pane::{TabMeta, ZenPane};
use crate::session_store::{SavedLeaf, SavedTab, SavedWindow};
use crate::split_tree::{SplitOrientation, ZenSplitTree};
use crate::tab_strip::{TabVisualState, ZenTabStrip};
use gtk4::glib;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;
use zenterm_config::Config;
use zenterm_pty::ContextKind;

#[derive(Clone)]
pub struct ZenWindow {
    pub window: adw::ApplicationWindow,
    pub tab_view: adw::TabView,
    pub tab_strip: ZenTabStrip,
    topbar: gtk4::Box,
    status_pill: gtk4::Button,
    hud_revealer: gtk4::Revealer,
    hud_label: gtk4::Label,
    hud_hide_source: Rc<RefCell<Option<glib::SourceId>>>,
    trees: Rc<RefCell<HashMap<usize, ZenSplitTree>>>,
    palette: CommandPalette,
    docker_picker: DockerPicker,
    search_pill: SearchPill,
    paste_guard: PasteGuardSheet,
    url_pill: UrlHoverPill,
    quick_select: Rc<RefCell<QuickSelectState>>,
    config: Rc<RefCell<Config>>,
    is_dark: Rc<RefCell<bool>>,
    on_spawn_window_with_page:
        Rc<RefCell<Option<Box<dyn Fn(adw::TabView, adw::TabPage, i32, i32)>>>>,
    on_open_settings: Rc<RefCell<Option<Box<dyn Fn(adw::ApplicationWindow)>>>>,
}

impl ZenWindow {
    pub fn new<W, S>(
        app: &adw::Application,
        config: Config,
        is_dark: bool,
        on_spawn_window_with_page: W,
        on_open_settings: S,
    ) -> Self
    where
        W: Fn(adw::TabView, adw::TabPage, i32, i32) + 'static,
        S: Fn(adw::ApplicationWindow) + 'static,
    {
        let window = adw::ApplicationWindow::new(app);
        window.add_css_class("zen");
        window.set_title(Some("zenterm"));
        window.set_default_size(1100, 720);

        let overlay = gtk4::Overlay::new();
        overlay.set_widget_name("window-overlay");
        window.set_content(Some(&overlay));

        let root_box = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        overlay.set_child(Some(&root_box));

        // Unified 48px CSD headerbar inside GtkWindowHandle (never call set_titlebar!)
        let win_handle = gtk4::WindowHandle::new();
        let topbar = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
        topbar.add_css_class("zen-topbar");
        win_handle.set_child(Some(&topbar));

        let start_controls = gtk4::WindowControls::new(gtk4::PackType::Start);
        let tab_view = adw::TabView::new();
        tab_view.set_shortcuts(adw::TabViewShortcuts::NONE);
        tab_view.set_hexpand(true);
        tab_view.set_vexpand(true);

        let tab_strip = ZenTabStrip::new(tab_view.clone());
        tab_strip.apply_tabs_config(config.tabs.clone());

        let new_tab_btn = gtk4::Button::from_icon_name("list-add-symbolic");
        new_tab_btn.add_css_class("zen-new-tab-btn");
        new_tab_btn.add_css_class("flat");
        new_tab_btn.set_valign(gtk4::Align::Center);
        new_tab_btn.set_focusable(false);
        new_tab_btn.set_focus_on_click(false);
        new_tab_btn.set_tooltip_text(Some("New Tab (Ctrl+Shift+T) · Right-click for containers"));
        new_tab_btn.set_action_name(Some("win.new-tab"));

        let drag_space = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
        drag_space.set_hexpand(true);
        drag_space.set_width_request(64);

        let status_pill = gtk4::Button::new();
        status_pill.add_css_class("zen-status-pill");
        status_pill.add_css_class("flat");
        status_pill.set_valign(gtk4::Align::Center);
        status_pill.set_focusable(false);
        status_pill.set_focus_on_click(false);
        status_pill.set_visible(false);

        let menu_model = gtk4::gio::Menu::new();
        let s1 = gtk4::gio::Menu::new();
        s1.append(Some("New Tab"), Some("win.new-tab"));
        s1.append(Some("New Window"), Some("win.new-window"));
        s1.append(Some("Attach to Container…"), Some("win.docker-picker"));
        s1.append(Some("Save Tabs Between Sessions"), Some("app.restore-session"));
        menu_model.append_section(None, &s1);
        let s2 = gtk4::gio::Menu::new();
        s2.append(Some("Command Palette…"), Some("win.command-palette"));
        s2.append(Some("Find…"), Some("win.find"));
        s2.append(Some("Split Right"), Some("win.split-horizontal"));
        s2.append(Some("Split Down"), Some("win.split-vertical"));
        menu_model.append_section(None, &s2);
        let s3 = gtk4::gio::Menu::new();
        s3.append(Some("Copy"), Some("win.copy"));
        s3.append(Some("Paste"), Some("win.paste"));
        s3.append(Some("Copy All Scrollback"), Some("win.copy-all"));
        menu_model.append_section(None, &s3);
        let s4 = gtk4::gio::Menu::new();
        s4.append(Some("Preferences…"), Some("win.settings"));
        menu_model.append_section(None, &s4);

        let menu_btn = gtk4::MenuButton::new();
        menu_btn.set_icon_name("open-menu-symbolic");
        menu_btn.add_css_class("zen-menu-btn");
        menu_btn.add_css_class("flat");
        menu_btn.set_valign(gtk4::Align::Center);
        menu_btn.set_focusable(false);
        menu_btn.set_focus_on_click(false);
        menu_btn.set_menu_model(Some(&menu_model));

        let end_controls = gtk4::WindowControls::new(gtk4::PackType::End);

        topbar.append(&start_controls);
        topbar.append(&tab_strip.scroller);
        topbar.append(&new_tab_btn);
        topbar.append(&drag_space);
        topbar.append(&status_pill);
        topbar.append(&menu_btn);
        topbar.append(&end_controls);

        let frame_box = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        frame_box.add_css_class("zen-frame");
        frame_box.set_hexpand(true);
        frame_box.set_vexpand(true);
        frame_box.append(&tab_view);

        root_box.append(&win_handle);
        root_box.append(&frame_box);

        let url_pill = UrlHoverPill::new(&overlay);
        let search_pill = SearchPill::new(&overlay);
        let palette = CommandPalette::new(&overlay);
        let docker_picker = DockerPicker::new(&overlay);
        let paste_guard = PasteGuardSheet::new(&overlay);

        // HUD pill overlay (bottom centre)
        let hud_revealer = gtk4::Revealer::new();
        hud_revealer.set_transition_type(gtk4::RevealerTransitionType::Crossfade);
        hud_revealer.set_transition_duration(140);
        hud_revealer.set_halign(gtk4::Align::Center);
        hud_revealer.set_valign(gtk4::Align::End);
        hud_revealer.set_margin_bottom(24);
        hud_revealer.set_can_target(false);

        let hud_label = gtk4::Label::new(None);
        hud_label.add_css_class("zen-hud-pill");
        hud_revealer.set_child(Some(&hud_label));
        overlay.add_overlay(&hud_revealer);

        let zw = Self {
            window,
            tab_view,
            tab_strip,
            topbar,
            status_pill,
            hud_revealer,
            hud_label,
            hud_hide_source: Rc::new(RefCell::new(None)),
            trees: Rc::new(RefCell::new(HashMap::new())),
            palette,
            docker_picker,
            search_pill,
            paste_guard,
            url_pill,
            quick_select: Rc::new(RefCell::new(QuickSelectState::default())),
            config: Rc::new(RefCell::new(config)),
            is_dark: Rc::new(RefCell::new(is_dark)),
            on_spawn_window_with_page: Rc::new(RefCell::new(Some(Box::new(
                on_spawn_window_with_page,
            )))),
            on_open_settings: Rc::new(RefCell::new(Some(Box::new(on_open_settings)))),
        };

        // Right-click on `+` opens Docker picker
        let plus_right = gtk4::GestureClick::new();
        plus_right.set_button(3);
        let zw_plus = zw.clone();
        plus_right.connect_pressed(move |_, _, _, _| {
            zw_plus.open_docker_picker();
        });
        new_tab_btn.add_controller(plus_right);

        zw.wire_overlays();
        zw.wire_actions();
        zw.wire_tab_events();
        zw.wire_window_events();
        zw
    }

    pub fn spawn_tab(
        &self,
        cwd: Option<PathBuf>,
        program_override: Option<(PathBuf, Vec<String>)>,
    ) {
        let cfg = self.config.borrow().clone();
        let dark = *self.is_dark.borrow();
        let inherited_cwd = cwd.or_else(|| self.active_pane().and_then(|p| p.cwd()));
        let Ok(pane) = ZenPane::new(cfg, dark, inherited_cwd, program_override) else {
            self.show_hud("Failed to spawn terminal PTY".to_string());
            return;
        };

        let tree = ZenSplitTree::new(pane.clone());
        let page = self.tab_view.append(&tree.root);
        self.register_tree_page(&page, tree.clone());
        self.wire_pane_callbacks(&page, &tree, &pane);
        self.tab_view.set_selected_page(&page);
        pane.grab_terminal_focus();
    }

    pub fn snapshot_window(&self) -> SavedWindow {
        let selected = self.tab_view.selected_page();
        let n = self.tab_view.n_pages();
        let mut active_tab = 0usize;
        let mut tabs = Vec::with_capacity(n as usize);
        for i in 0..n {
            let page = self.tab_view.nth_page(i);
            if selected.as_ref() == Some(&page) {
                active_tab = tabs.len();
            }
            if let Some(tree) = self.tree_for_page(&page) {
                tabs.push(tree.to_saved_tab());
            }
        }
        SavedWindow {
            width: self.window.width().max(600),
            height: self.window.height().max(400),
            active_tab,
            tabs,
        }
    }

    pub fn restore_tab(&self, saved: &SavedTab) -> bool {
        let cfg = self.config.borrow().clone();
        let dark = *self.is_dark.borrow();
        let mut spawn_leaf = |leaf: &SavedLeaf| -> Option<ZenPane> {
            let cwd = leaf
                .cwd
                .as_ref()
                .map(PathBuf::from)
                .filter(|p| p.is_dir());
            let prog = leaf
                .program
                .as_ref()
                .map(|p| (PathBuf::from(p), leaf.args.clone()));
            let pane = ZenPane::new(cfg.clone(), dark, cwd.clone(), prog.clone())
                .or_else(|_| {
                    if prog.is_some() {
                        ZenPane::new(cfg.clone(), dark, cwd, None)
                    } else {
                        Err(std::io::Error::new(
                            std::io::ErrorKind::Other,
                            "spawn failed",
                        ))
                    }
                })
                .ok()?;
            if let Some(custom) = &leaf.custom_title {
                pane.set_custom_title(Some(custom.clone()));
            }
            Some(pane)
        };

        let Some(tree) = ZenSplitTree::from_saved_tab(saved, &mut spawn_leaf) else {
            return false;
        };

        let page = self.tab_view.append(&tree.root);
        self.register_tree_page(&page, tree.clone());
        for pane in tree.all_panes() {
            self.wire_pane_callbacks(&page, &tree, &pane);
        }
        true
    }

    pub fn split_active(
        &self,
        orientation: SplitOrientation,
        program_override: Option<(PathBuf, Vec<String>)>,
    ) {
        let Some(page) = self.tab_view.selected_page() else {
            return;
        };
        let Some(tree) = self.tree_for_page(&page) else {
            return;
        };
        let cfg = self.config.borrow().clone();
        let dark = *self.is_dark.borrow();
        let inherited_cwd = tree.active_pane().and_then(|p| p.cwd());
        let Ok(pane) = ZenPane::new(cfg, dark, inherited_cwd, program_override) else {
            self.show_hud("Failed to spawn split PTY".to_string());
            return;
        };
        tree.split_active(orientation, pane.clone());
        self.wire_pane_callbacks(&page, &tree, &pane);
        self.sync_page_visual(&page, &tree);
    }

    fn register_tree_page(&self, page: &adw::TabPage, tree: ZenSplitTree) {
        let key = tree.root.as_ptr() as usize;
        self.trees.borrow_mut().insert(key, tree.clone());
        let zw = self.clone();
        let page_weak = page.downgrade();
        let tree_c = tree.clone();
        tree.set_on_structure_changed(move || {
            if let Some(p) = page_weak.upgrade() {
                zw.sync_page_visual(&p, &tree_c);
            }
        });
        self.sync_page_visual(page, &tree);
    }

    fn wire_pane_callbacks(&self, page: &adw::TabPage, tree: &ZenSplitTree, pane: &ZenPane) {
        let zw_meta = self.clone();
        let page_weak = page.downgrade();
        let tree_c1 = tree.clone();

        let zw_hud = self.clone();

        let zw_close = self.clone();
        let page_weak2 = page.downgrade();
        let tree_c2 = tree.clone();
        let pane_c2 = pane.clone();

        let tree_c3 = tree.clone();
        let pane_c3 = pane.clone();
        let pane_meta = pane.clone();

        let zw_url = self.clone();

        let zw_paste = self.clone();
        let pane_c4 = pane.clone();

        pane.set_callbacks(
            move |meta| {
                if let Some(p) = page_weak.upgrade() {
                    if tree_c1
                        .active_pane()
                        .is_some_and(|ap| ap.root == pane_meta.root)
                        || tree_c1.pane_count() == 1
                    {
                        p.set_title(&meta.title);
                        zw_meta.sync_page_visual(&p, &tree_c1);
                    }
                }
            },
            move |msg| {
                zw_hud.show_hud(msg);
            },
            move || {
                if tree_c2.close_pane(&pane_c2) {
                    if let Some(p) = page_weak2.upgrade() {
                        zw_close.tab_view.close_page(&p);
                    }
                }
            },
            move || {
                tree_c3.focus_pane(&pane_c3);
            },
            move |hovered, rel_x| {
                zw_url.url_pill.update(hovered, rel_x);
            },
            move |text, report, target| {
                zw_paste
                    .paste_guard
                    .open(pane_c4.clone(), text, report, target);
            },
        );
    }

    fn sync_page_visual(&self, page: &adw::TabPage, tree: &ZenSplitTree) {
        let Some(active) = tree.active_pane() else {
            return;
        };
        let meta = active.current_meta();
        if page.title() != meta.title {
            page.set_title(&meta.title);
        }
        let vis = TabVisualState {
            meta: meta.clone(),
            layout_rects: tree.layout_rects(),
            pane_count: tree.pane_count(),
            is_zoomed: tree.is_zoomed(),
        };
        self.tab_strip.update_page_visual(page, vis);
        if self.tab_view.selected_page().as_ref() == Some(page) {
            self.update_window_context_tint(&meta);
        }
    }

    fn tree_for_page(&self, page: &adw::TabPage) -> Option<ZenSplitTree> {
        let key = page.child().as_ptr() as usize;
        self.trees.borrow().get(&key).cloned()
    }

    pub fn active_tree(&self) -> Option<ZenSplitTree> {
        let page = self.tab_view.selected_page()?;
        self.tree_for_page(&page)
    }

    pub fn active_pane(&self) -> Option<ZenPane> {
        self.active_tree()?.active_pane()
    }

    pub fn focus_active_pane(&self) {
        if let Some(p) = self.active_pane() {
            p.grab_terminal_focus();
        }
    }

    pub fn topbar_height(&self) -> i32 {
        self.topbar.height()
    }

    pub fn any_overlay_open(&self) -> bool {
        self.palette.is_open()
            || self.docker_picker.is_open()
            || self.search_pill.container.is_visible()
            || self.paste_guard.scrim.is_visible()
    }

    pub fn apply_config_and_theme(&self, config: Config, is_dark: bool) {
        *self.config.borrow_mut() = config.clone();
        *self.is_dark.borrow_mut() = is_dark;
        self.tab_strip.apply_tabs_config(config.tabs.clone());
        for tree in self.trees.borrow().values() {
            for pane in tree.all_panes() {
                pane.apply_config_and_theme(config.clone(), is_dark);
            }
        }
        if let Some(p) = self.active_pane() {
            let meta = p.current_meta();
            self.update_window_context_tint(&meta);
        }
    }

    pub fn set_config_error_pill(&self, msg: Option<String>) {
        if let Some(err) = msg {
            self.status_pill.set_label(&err);
            self.status_pill.set_visible(true);
        } else {
            self.status_pill.set_visible(false);
        }
    }

    pub fn show_hud(&self, msg: String) {
        self.hud_label.set_text(&msg);
        self.hud_revealer.set_reveal_child(true);
        if let Some(old) = self.hud_hide_source.borrow_mut().take() {
            old.remove();
        }
        let rev_weak = self.hud_revealer.downgrade();
        let src_cell = Rc::clone(&self.hud_hide_source);
        let src = glib::timeout_add_local_once(Duration::from_millis(1200), move || {
            if let Some(r) = rev_weak.upgrade() {
                r.set_reveal_child(false);
            }
            *src_cell.borrow_mut() = None;
        });
        *self.hud_hide_source.borrow_mut() = Some(src);
    }

    fn update_window_context_tint(&self, meta: &TabMeta) {
        self.window.remove_css_class("zen-ctx-container");
        self.window.remove_css_class("zen-ctx-ssh");
        self.window.remove_css_class("zen-ctx-root");

        let cfg = self.config.borrow();
        if cfg.appearance.context_tint == zenterm_config::ContextTint::Off
            && meta.context_kind != ContextKind::Root
        {
            return;
        }
        match meta.context_kind {
            ContextKind::Container => self.window.add_css_class("zen-ctx-container"),
            ContextKind::Ssh => self.window.add_css_class("zen-ctx-ssh"),
            ContextKind::Root => self.window.add_css_class("zen-ctx-root"),
            ContextKind::Local => {}
        }
        let _ = &self.topbar;
    }

    fn wire_overlays(&self) {
        let zw = self.clone();
        let restore = move || {
            if let Some(p) = zw.active_pane() {
                p.grab_terminal_focus();
            }
        };

        self.palette.set_on_close(restore.clone());
        self.search_pill.set_on_close(restore.clone());
        self.paste_guard.set_on_close(restore.clone());

        let zw_d = self.clone();
        self.docker_picker.set_callbacks(
            move |container, as_split, as_root| {
                let cmd = container_spawn_command(&container, as_root);
                if as_split {
                    zw_d.split_active(SplitOrientation::Horizontal, Some(cmd));
                } else {
                    zw_d.spawn_tab(None, Some(cmd));
                }
            },
            restore,
        );

        // QuickSelect window-level capture controller
        let qs_ctrl = gtk4::EventControllerKey::new();
        qs_ctrl.set_propagation_phase(gtk4::PropagationPhase::Capture);
        let zw_qs = self.clone();
        qs_ctrl.connect_key_pressed(move |_, keyval, _, state| {
            let mut qs = zw_qs.quick_select.borrow_mut();
            if !qs.active {
                return glib::Propagation::Proceed;
            }
            if keyval == gtk4::gdk::Key::Escape {
                if let Some(p) = qs.pane.take() {
                    p.set_quick_select(None);
                }
                qs.active = false;
                qs.matches.clear();
                qs.typed.clear();
                drop(qs);
                zw_qs.hud_revealer.set_reveal_child(false);
                return glib::Propagation::Stop;
            }
            if keyval == gtk4::gdk::Key::BackSpace {
                qs.typed.pop();
                if let Some(p) = &qs.pane {
                    p.set_quick_select(Some((qs.matches.clone(), qs.typed.clone())));
                }
                return glib::Propagation::Stop;
            }
            if let Some(ch) = keyval.to_unicode() {
                if ch.is_ascii_alphabetic() {
                    let lc = ch.to_ascii_lowercase();
                    qs.typed.push(lc);
                    let typed_now = qs.typed.clone();
                    let exact = qs.matches.iter().find(|m| m.label == typed_now).cloned();
                    let any_prefix = qs.matches.iter().any(|m| m.label.starts_with(&typed_now));

                    if let Some(matched) = exact {
                        if let Some(p) = qs.pane.take() {
                            p.set_quick_select(None);
                            let shift = state.contains(gtk4::gdk::ModifierType::SHIFT_MASK);
                            let ctrl = state.contains(gtk4::gdk::ModifierType::CONTROL_MASK);
                            if ctrl {
                                let _ = gtk4::gio::AppInfo::launch_default_for_uri(
                                    &matched.text,
                                    gtk4::gio::AppLaunchContext::NONE,
                                );
                            } else {
                                if let Some(d) = gtk4::gdk::Display::default() {
                                    d.clipboard().set_text(&matched.text);
                                }
                                if shift {
                                    p.write_paste_text(&matched.text);
                                }
                            }
                            zw_qs.show_hud(format!("Copied {}", matched.text));
                        }
                        qs.active = false;
                        qs.matches.clear();
                        qs.typed.clear();
                        return glib::Propagation::Stop;
                    } else if !any_prefix {
                        qs.typed.pop();
                    }
                    if let Some(p) = &qs.pane {
                        p.set_quick_select(Some((qs.matches.clone(), qs.typed.clone())));
                    }
                    return glib::Propagation::Stop;
                }
            }
            glib::Propagation::Stop
        });
        self.window.add_controller(qs_ctrl);
    }

    pub fn open_command_palette(&self) {
        if self.palette.is_open() {
            self.palette.close();
            return;
        }
        let mut items = Vec::new();
        let actions: [(&str, &str, &str); 15] = [
            ("New Tab", "win.new-tab", "Ctrl+Shift+T"),
            ("New Window", "win.new-window", "Ctrl+Shift+N"),
            ("Close Pane / Tab", "win.close-tab", "Ctrl+Shift+W"),
            ("Split Right", "win.split-horizontal", "Ctrl+Shift+E"),
            ("Split Down", "win.split-vertical", "Ctrl+Shift+O"),
            ("Toggle Pane Zoom", "win.toggle-zoom", "Ctrl+Shift+Z"),
            ("Attach to Docker / Podman Container", "win.docker-picker", "Ctrl+Shift+D"),
            ("Find in Terminal", "win.find", "Ctrl+Shift+F"),
            ("QuickSelect Hints", "win.quick-select", "Ctrl+Shift+Space"),
            ("Copy Selection", "win.copy", "Ctrl+Shift+C"),
            ("Paste Clipboard", "win.paste", "Ctrl+Shift+V"),
            ("Copy All Scrollback", "win.copy-all", "Ctrl+Shift+A"),
            ("Clear Scrollback", "win.clear-scrollback", ""),
            ("Reset Font Size", "win.font-reset", "Ctrl+0"),
            ("Open Settings", "win.settings", "Ctrl+,"),
        ];
        for (label, act, shortcut) in actions {
            let win = self.window.clone();
            let act_name = act.strip_prefix("win.").unwrap_or(act).to_string();
            items.push(PaletteItem {
                category: "Command",
                prefix: '>',
                label: label.to_string(),
                secondary: String::new(),
                shortcut,
                action: Rc::new(move || {
                    gtk4::prelude::ActionGroupExt::activate_action(&win, &act_name, None);
                }),
            });
        }

        let n = self.tab_view.n_pages();
        for i in 0..n {
            let page = self.tab_view.nth_page(i);
            let tv = self.tab_view.clone();
            let page_c = page.clone();
            let secondary = self
                .tree_for_page(&page)
                .and_then(|t| t.active_pane())
                .and_then(|p| p.current_meta().full_cwd)
                .unwrap_or_default();
            items.push(PaletteItem {
                category: "Tab",
                prefix: '@',
                label: format!("{} · Tab {}", page.title(), i + 1),
                secondary,
                shortcut: "",
                action: Rc::new(move || {
                    tv.set_selected_page(&page_c);
                }),
            });
        }

        self.palette.open(items, self.window.width());
    }

    pub fn open_docker_picker(&self) {
        if self.docker_picker.is_open() {
            self.docker_picker.close();
        } else {
            self.docker_picker.open();
        }
    }

    pub fn open_quick_select(&self) {
        let Some(pane) = self.active_pane() else {
            return;
        };
        let matches = pane.find_quick_select_matches();
        if matches.is_empty() {
            self.show_hud("QuickSelect: no links or hashes visible".to_string());
            return;
        }
        pane.set_quick_select(Some((matches.clone(), String::new())));
        let mut qs = self.quick_select.borrow_mut();
        qs.active = true;
        qs.pane = Some(pane);
        qs.matches = matches;
        qs.typed.clear();
        self.hud_label
            .set_text("QuickSelect · type label · ⇧ paste · ⌃ open · Esc");
        self.hud_revealer.set_reveal_child(true);
    }

    fn wire_tab_events(&self) {
        let zw = self.clone();
        self.tab_strip.set_callbacks(
            move |page, new_title| {
                if let Some(tree) = zw.tree_for_page(&page) {
                    if let Some(pane) = tree.active_pane() {
                        pane.set_custom_title(new_title);
                    }
                }
            },
            {
                let zw2 = self.clone();
                move |src_view, page| {
                    if let Some(cb) = &*zw2.on_spawn_window_with_page.borrow() {
                        cb(src_view, page, zw2.window.width(), zw2.window.height());
                    }
                }
            },
        );

        let zw = self.clone();
        self.tab_view.connect_selected_page_notify(move |tv| {
            if let Some(page) = tv.selected_page() {
                if let Some(tree) = zw.tree_for_page(&page) {
                    if let Some(pane) = tree.active_pane() {
                        pane.grab_terminal_focus();
                        zw.sync_page_visual(&page, &tree);
                    }
                }
            }
        });

        let zw = self.clone();
        self.tab_view.connect_page_attached(move |_, page, _| {
            if let Some(tree) = zw.tree_for_page(page) {
                zw.register_tree_page(page, tree);
            }
        });

        let zw = self.clone();
        self.tab_view.connect_close_page(move |tv, page| {
            let key = page.child().as_ptr() as usize;
            zw.trees.borrow_mut().remove(&key);
            tv.close_page_finish(page, true);
            if tv.n_pages() == 0 {
                zw.window.close();
            }
            glib::Propagation::Stop
        });

        let zw = self.clone();
        self.tab_view.connect_page_detached(move |tv, page, _| {
            let key = page.child().as_ptr() as usize;
            zw.trees.borrow_mut().remove(&key);
            if tv.n_pages() == 0 {
                zw.window.close();
            }
        });
    }

    fn wire_window_events(&self) {
        let zw = self.clone();
        self.window.connect_is_active_notify(move |win| {
            let active = win.is_active();
            zw.tab_strip.set_backdrop(!active);
            if let Some(pane) = zw.active_pane() {
                pane.set_window_focused(active);
                if active && !zw.any_overlay_open() {
                    pane.grab_terminal_focus();
                }
            }
        });
    }

    fn wire_actions(&self) {
        let add_action = |name: &str, f: Box<dyn Fn()>| {
            let action = gtk4::gio::SimpleAction::new(name, None);
            action.connect_activate(move |_, _| f());
            self.window.add_action(&action);
        };

        let zw = self.clone();
        add_action("new-tab", Box::new(move || zw.spawn_tab(None, None)));

        let zw = self.clone();
        add_action(
            "close-tab",
            Box::new(move || {
                if let Some(p) = zw.tab_view.selected_page() {
                    if let Some(tree) = zw.tree_for_page(&p) {
                        if tree.close_active() {
                            zw.tab_view.close_page(&p);
                        }
                    } else {
                        zw.tab_view.close_page(&p);
                    }
                }
            }),
        );

        let zw = self.clone();
        add_action(
            "split-horizontal",
            Box::new(move || zw.split_active(SplitOrientation::Horizontal, None)),
        );

        let zw = self.clone();
        add_action(
            "split-vertical",
            Box::new(move || zw.split_active(SplitOrientation::Vertical, None)),
        );

        let zw = self.clone();
        add_action(
            "toggle-zoom",
            Box::new(move || {
                if let Some(tree) = zw.active_tree() {
                    let (zoomed, idx, total) = tree.toggle_zoom();
                    if zoomed {
                        zw.show_hud(format!("Zoomed · {idx} of {total} · Ctrl+Shift+Z"));
                    }
                }
            }),
        );

        for (name, dx, dy) in [
            ("focus-left", -1, 0),
            ("focus-right", 1, 0),
            ("focus-up", 0, -1),
            ("focus-down", 0, 1),
        ] {
            let zw = self.clone();
            add_action(
                name,
                Box::new(move || {
                    if let Some(tree) = zw.active_tree() {
                        tree.focus_direction(dx, dy);
                    }
                }),
            );
        }

        for (name, dx, dy) in [
            ("resize-left", -1, 0),
            ("resize-right", 1, 0),
            ("resize-up", 0, -1),
            ("resize-down", 0, 1),
        ] {
            let zw = self.clone();
            add_action(
                name,
                Box::new(move || {
                    if let Some(tree) = zw.active_tree() {
                        tree.resize_active(dx, dy);
                    }
                }),
            );
        }

        let zw = self.clone();
        add_action(
            "prev-prompt",
            Box::new(move || {
                if let Some(p) = zw.active_pane() {
                    p.scroll_to_prompt(-1);
                }
            }),
        );

        let zw = self.clone();
        add_action(
            "next-prompt",
            Box::new(move || {
                if let Some(p) = zw.active_pane() {
                    p.scroll_to_prompt(1);
                }
            }),
        );

        let zw = self.clone();
        add_action("command-palette", Box::new(move || zw.open_command_palette()));

        let zw = self.clone();
        add_action("docker-picker", Box::new(move || zw.open_docker_picker()));

        let zw = self.clone();
        add_action(
            "find",
            Box::new(move || {
                if let Some(p) = zw.active_pane() {
                    zw.search_pill.open_for_pane(p);
                }
            }),
        );

        let zw = self.clone();
        add_action("quick-select", Box::new(move || zw.open_quick_select()));

        let zw = self.clone();
        add_action(
            "new-window",
            Box::new(move || {
                if let Some(app) = zw.window.application() {
                    app.activate();
                }
            }),
        );

        let zw = self.clone();
        add_action(
            "copy",
            Box::new(move || {
                if let Some(p) = zw.active_pane() {
                    p.copy_selection();
                }
            }),
        );

        let zw = self.clone();
        add_action(
            "paste",
            Box::new(move || {
                if let Some(p) = zw.active_pane() {
                    p.paste_clipboard();
                }
            }),
        );

        let zw = self.clone();
        add_action(
            "copy-all",
            Box::new(move || {
                if let Some(p) = zw.active_pane() {
                    p.copy_all_scrollback();
                }
            }),
        );

        let zw = self.clone();
        add_action(
            "select-all",
            Box::new(move || {
                if let Some(p) = zw.active_pane() {
                    p.select_all();
                }
            }),
        );

        let zw = self.clone();
        add_action(
            "clear-scrollback",
            Box::new(move || {
                if let Some(p) = zw.active_pane() {
                    p.clear_scrollback();
                }
            }),
        );

        let zw = self.clone();
        add_action(
            "prev-tab",
            Box::new(move || {
                let n = zw.tab_view.n_pages();
                if n > 1 {
                    if let Some(p) = zw.tab_view.selected_page() {
                        let idx = zw.tab_view.page_position(&p);
                        let next = if idx == 0 { n - 1 } else { idx - 1 };
                        zw.tab_view.set_selected_page(&zw.tab_view.nth_page(next));
                    }
                }
            }),
        );

        let zw = self.clone();
        add_action(
            "next-tab",
            Box::new(move || {
                let n = zw.tab_view.n_pages();
                if n > 1 {
                    if let Some(p) = zw.tab_view.selected_page() {
                        let idx = zw.tab_view.page_position(&p);
                        let next = (idx + 1) % n;
                        zw.tab_view.set_selected_page(&zw.tab_view.nth_page(next));
                    }
                }
            }),
        );

        let zw = self.clone();
        add_action(
            "font-inc",
            Box::new(move || {
                if let Some(p) = zw.active_pane() {
                    p.adjust_font_size(1.0);
                }
            }),
        );
        let zw = self.clone();
        add_action(
            "font-dec",
            Box::new(move || {
                if let Some(p) = zw.active_pane() {
                    p.adjust_font_size(-1.0);
                }
            }),
        );
        let zw = self.clone();
        add_action(
            "font-reset",
            Box::new(move || {
                if let Some(p) = zw.active_pane() {
                    p.reset_font_size();
                }
            }),
        );

        let zw = self.clone();
        add_action(
            "settings",
            Box::new(move || {
                if let Some(cb) = &*zw.on_open_settings.borrow() {
                    cb(zw.window.clone());
                }
            }),
        );

        for i in 1..=9 {
            let zw = self.clone();
            let name = format!("tab-{i}");
            add_action(
                &name,
                Box::new(move || {
                    let n = zw.tab_view.n_pages();
                    let target = (i - 1).min(n - 1);
                    if n > 0 {
                        zw.tab_view
                            .set_selected_page(&zw.tab_view.nth_page(target));
                    }
                }),
            );
        }
    }
}
