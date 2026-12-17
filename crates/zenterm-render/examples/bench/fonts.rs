use std::cell::RefCell;
use std::rc::Rc;
use zenterm_config::FontConfig;
use zenterm_render::FontEngine;

/// How a pane obtains its font engine (shared between panes with identical
/// settings). Kept in its own file so an older tree can swap in
/// `FontEngine::new` for before/after comparisons.
pub fn acquire_fonts(cfg: FontConfig, scale: f64, dark: bool) -> Rc<RefCell<FontEngine>> {
    FontEngine::shared(cfg, scale, dark)
}
