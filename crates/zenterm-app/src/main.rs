mod app;
mod drag;
mod gl_loader;
mod history;
mod overlays;
mod pane;
mod program_icon;
mod renderer;
mod safe_triangle;
mod session_store;
mod settings;
mod shortcuts;
mod split_tree;
mod tab_strip;
mod term_area;
mod window;

fn main() -> gtk4::glib::ExitCode {
    renderer::pick();
    app::run()
}
