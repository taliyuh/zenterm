mod app;
mod drag;
mod gl_loader;
mod history;
mod overlays;
mod pane;
mod session_store;
mod settings;
mod split_tree;
mod tab_strip;
mod window;

fn main() -> gtk4::glib::ExitCode {
    app::run()
}
