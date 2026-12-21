use crate::split_tree::{LayoutRect, ZenSplitTree};
use gtk4::glib;
use gtk4::prelude::*;
use libadwaita as adw;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

/// Share of the tab a pane docked at one of the tab's outer edges takes.
pub const DOCK_FRACTION: f64 = 1.0 / 3.0;
/// How close (px) to the tab's outer edge the pointer must be to dock there.
const DOCK_BAND: f64 = 20.0;
/// How close to a pane's edge (as a share of the pane) splits that pane.
const EDGE_THRESHOLD: f64 = 0.28;
/// How far (px) the pointer must move past a zone's border before the
/// preview switches zones, so it doesn't flicker on the border.
const HYSTERESIS: f64 = 6.0;

/// What a zenterm drag carries: the id of a payload in this thread's
/// registry. The type has no serializer, so no other process can read it.
/// Other apps see nothing to accept, which keeps the drag from being
/// dropped into them as text.
#[derive(Clone, Copy, Debug, PartialEq, Eq, glib::Boxed)]
#[boxed_type(name = "ZenTermDragToken")]
pub struct DragToken(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropZone {
    Center,
    Left,
    Right,
    Top,
    Bottom,
    RootLeft,
    RootRight,
    RootTop,
    RootBottom,
}

impl DropZone {
    pub fn label(self) -> &'static str {
        match self {
            DropZone::Center => "Swap Pane",
            DropZone::Left => "Split Left",
            DropZone::Right => "Split Right",
            DropZone::Top => "Split Top",
            DropZone::Bottom => "Split Bottom",
            DropZone::RootLeft => "Dock Left",
            DropZone::RootRight => "Dock Right",
            DropZone::RootTop => "Dock Top",
            DropZone::RootBottom => "Dock Bottom",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ViewportDropTarget {
    pub leaf_id: Option<u64>,
    pub zone: DropZone,
    pub preview_rect: (f64, f64, f64, f64),
}

pub enum DragPayload {
    Tab {
        source_view: adw::TabView,
        page: adw::TabPage,
        tree: ZenSplitTree,
    },
    Pane {
        source_view: adw::TabView,
        source_page: adw::TabPage,
        source_tree: ZenSplitTree,
        leaf_id: u64,
    },
}

thread_local! {
    static DRAG_REGISTRY: RefCell<HashMap<u64, DragPayload>> = RefCell::new(HashMap::new());
    static ACTIVE_DRAG_ID: Cell<Option<u64>> = const { Cell::new(None) };
    static NEXT_DRAG_ID: Cell<u64> = const { Cell::new(1) };
    /// How many zenterm windows the drag is over: 0 or 1, briefly 2.
    static OVER_WINDOWS: Cell<i32> = const { Cell::new(0) };
}

/// Stores `payload` for the drag about to start and returns its id and the
/// content the drag source should offer.
pub fn register_drag(payload: DragPayload) -> (u64, gtk4::gdk::ContentProvider) {
    let id = NEXT_DRAG_ID.with(|n| {
        let id = n.get();
        n.set(id + 1);
        id
    });
    DRAG_REGISTRY.with(|r| {
        r.borrow_mut().insert(id, payload);
    });
    ACTIVE_DRAG_ID.with(|c| c.set(Some(id)));
    let content = gtk4::gdk::ContentProvider::for_value(&DragToken(id).to_value());
    (id, content)
}

/// A drop target that accepts zenterm drags and nothing else.
pub fn new_drop_target() -> gtk4::DropTarget {
    gtk4::DropTarget::new(DragToken::static_type(), gtk4::gdk::DragAction::MOVE)
}

/// Removes and returns the payload a dropped value refers to. `None` if the
/// value isn't a zenterm drag or another drop target already took it.
pub fn take_dropped(value: &glib::Value) -> Option<DragPayload> {
    let DragToken(id) = value.get::<DragToken>().ok()?;
    take_drag(id)
}

pub fn take_drag(id: u64) -> Option<DragPayload> {
    ACTIVE_DRAG_ID.with(|c| {
        if c.get() == Some(id) {
            c.set(None);
        }
    });
    DRAG_REGISTRY.with(|r| r.borrow_mut().remove(&id))
}

pub fn cancel_drag(id: u64) {
    ACTIVE_DRAG_ID.with(|c| {
        if c.get() == Some(id) {
            c.set(None);
        }
    });
    DRAG_REGISTRY.with(|r| {
        r.borrow_mut().remove(&id);
    });
}

pub fn peek_active_drag<R>(f: impl FnOnce(&DragPayload) -> R) -> Option<R> {
    let id = ACTIVE_DRAG_ID.with(|c| c.get())?;
    DRAG_REGISTRY.with(|r| r.borrow().get(&id).map(f))
}

/// How long after a drag was cancelled a release of Esc still means that Esc
/// cancelled it.
const ESC_GRACE: Duration = Duration::from_millis(200);

/// Lets `released_outside` know when a drag is over `window`.
pub fn watch_window(window: &impl IsA<gtk4::Widget>) {
    let over = gtk4::DropControllerMotion::new();
    over.connect_contains_pointer_notify(|c| {
        OVER_WINDOWS.with(|n| n.set(n.get() + if c.contains_pointer() { 1 } else { -1 }));
    });
    window.add_controller(over);
}

/// Call this when a drag from `source` was cancelled. If it was let go outside
/// every zenterm window, returns true and calls `f` once the drag has finished.
///
/// Wayland reports letting go over another app or the desktop exactly like
/// pressing Esc. Only after Esc does the key's release reach our window.
pub fn released_outside(
    source: &gtk4::DragSource,
    reason: gtk4::gdk::DragCancelReason,
    f: impl FnOnce() + 'static,
) -> bool {
    use gtk4::gdk::DragCancelReason;
    if reason == DragCancelReason::NoTarget {
        glib::idle_add_local_once(f);
        return true;
    }
    let root = source.widget().and_then(|w| w.root());
    let (DragCancelReason::Error, true, Some(root)) = (reason, OVER_WINDOWS.with(Cell::get) == 0, root) else {
        return false;
    };
    let keys = gtk4::EventControllerKey::new();
    keys.set_propagation_phase(gtk4::PropagationPhase::Capture);
    let esc = Rc::new(Cell::new(false));
    let esc_c = Rc::clone(&esc);
    keys.connect_key_released(move |_, key, _, _| esc_c.set(esc_c.get() || key == gtk4::gdk::Key::Escape));
    root.add_controller(keys.clone());
    glib::timeout_add_local_once(ESC_GRACE, move || {
        root.remove_controller(&keys);
        if !esc.get() {
            f();
        }
    });
    true
}

/// Whether `page` is still one of `view`'s pages. Drops are applied after
/// the drag ends, by which time a tab may have closed.
pub fn view_has_page(view: &adw::TabView, page: &adw::TabPage) -> bool {
    (0..view.n_pages()).any(|i| view.nth_page(i) == *page)
}

/// What the viewport drop zones depend on besides the pointer.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DropContext {
    /// Viewport size in px.
    pub width: f64,
    pub height: f64,
    /// The dragged pane, when it already lives in this tab: the centre of
    /// another pane swaps the two, and its own area accepts nothing. `None`
    /// for tabs and for panes from other tabs: the centre splits right.
    pub dragged_leaf_id: Option<u64>,
    /// The tab is zoomed, so its other panes can't be seen. Only docking at
    /// the tab's outer edges is offered, which is what the preview shows.
    pub dock_only: bool,
    /// Smallest pane (px) a split or dock may leave; 0 means no limit.
    pub min_pane_w: f64,
    pub min_pane_h: f64,
}

fn dock_target(ctx: &DropContext, zone: DropZone) -> Option<ViewportDropTarget> {
    let (w, h, f) = (ctx.width, ctx.height, DOCK_FRACTION);
    let w_ok = w * f >= ctx.min_pane_w;
    let h_ok = h * f >= ctx.min_pane_h;
    let (ok, preview_rect) = match zone {
        DropZone::RootLeft => (w_ok, (0.0, 0.0, w * f, h)),
        DropZone::RootRight => (w_ok, (w - w * f, 0.0, w * f, h)),
        DropZone::RootTop => (h_ok, (0.0, 0.0, w, h * f)),
        DropZone::RootBottom => (h_ok, (0.0, h - h * f, w, h * f)),
        _ => return None,
    };
    ok.then_some(ViewportDropTarget {
        leaf_id: None,
        zone,
        preview_rect,
    })
}

/// Distance (px) from the point to the rect; 0 inside it.
fn distance_to(r: &LayoutRect, ctx: &DropContext, x: f64, y: f64) -> f64 {
    let x0 = r.x as f64 * ctx.width;
    let y0 = r.y as f64 * ctx.height;
    let x1 = x0 + r.w as f64 * ctx.width;
    let y1 = y0 + r.h as f64 * ctx.height;
    let dx = (x0 - x).max(0.0).max(x - x1);
    let dy = (y0 - y).max(0.0).max(y - y1);
    dx.hypot(dy)
}

/// The drop zone under (x, y) in viewport px. `rects` are the visible panes,
/// as shares of the viewport.
pub fn compute_viewport_drop_target(
    rects: &[LayoutRect],
    ctx: &DropContext,
    x: f64,
    y: f64,
) -> Option<ViewportDropTarget> {
    let (width, height) = (ctx.width, ctx.height);
    if width <= 1.0 || height <= 1.0 || rects.is_empty() || x < 0.0 || y < 0.0 || x > width || y > height {
        return None;
    }

    let nearest_first = |mut c: Vec<(f64, DropZone)>| {
        c.sort_by(|a, b| a.0.total_cmp(&b.0));
        c
    };

    if ctx.dock_only {
        // A pane can't be rearranged inside a zoomed tab: its siblings are hidden.
        if ctx.dragged_leaf_id.is_some() {
            return None;
        }
        let (lx, ly) = (x / width, y / height);
        let edges = nearest_first(vec![
            (lx, DropZone::RootLeft),
            (1.0 - lx, DropZone::RootRight),
            (ly, DropZone::RootTop),
            (1.0 - ly, DropZone::RootBottom),
        ]);
        return edges
            .into_iter()
            .filter(|(d, _)| *d < EDGE_THRESHOLD)
            .find_map(|(_, z)| dock_target(ctx, z))
            .or_else(|| dock_target(ctx, DropZone::RootRight))
            .or_else(|| dock_target(ctx, DropZone::RootBottom));
    }

    if rects.len() >= 2 {
        let edges = nearest_first(vec![
            (x, DropZone::RootLeft),
            (width - x, DropZone::RootRight),
            (y, DropZone::RootTop),
            (height - y, DropZone::RootBottom),
        ]);
        if let Some(t) = edges
            .into_iter()
            .filter(|(d, _)| *d < DOCK_BAND)
            .find_map(|(_, z)| dock_target(ctx, z))
        {
            return Some(t);
        }
    }

    // The pane under the pointer, or the nearest one when the pointer is in
    // the gap between two panes.
    let rect = rects
        .iter()
        .min_by(|a, b| distance_to(a, ctx, x, y).total_cmp(&distance_to(b, ctx, x, y)))?;

    if ctx.dragged_leaf_id == Some(rect.leaf_id) {
        return None;
    }

    let px = rect.x as f64 * width;
    let py = rect.y as f64 * height;
    let pw = rect.w as f64 * width;
    let ph = rect.h as f64 * height;
    let lx = ((x - px) / pw.max(1e-6)).clamp(0.0, 1.0);
    let ly = ((y - py) / ph.max(1e-6)).clamp(0.0, 1.0);

    let split = |zone: DropZone| -> Option<ViewportDropTarget> {
        let w_ok = pw * 0.5 >= ctx.min_pane_w;
        let h_ok = ph * 0.5 >= ctx.min_pane_h;
        let (ok, preview_rect) = match zone {
            DropZone::Left => (w_ok, (px, py, pw * 0.5, ph)),
            DropZone::Right => (w_ok, (px + pw * 0.5, py, pw * 0.5, ph)),
            DropZone::Top => (h_ok, (px, py, pw, ph * 0.5)),
            DropZone::Bottom => (h_ok, (px, py + ph * 0.5, pw, ph * 0.5)),
            _ => return None,
        };
        ok.then_some(ViewportDropTarget {
            leaf_id: Some(rect.leaf_id),
            zone,
            preview_rect,
        })
    };

    let edges = nearest_first(vec![
        (lx, DropZone::Left),
        (1.0 - lx, DropZone::Right),
        (ly, DropZone::Top),
        (1.0 - ly, DropZone::Bottom),
    ]);
    if let Some(t) = edges
        .into_iter()
        .filter(|(d, _)| *d < EDGE_THRESHOLD)
        .find_map(|(_, z)| split(z))
    {
        return Some(t);
    }

    if ctx.dragged_leaf_id.is_some() {
        Some(ViewportDropTarget {
            leaf_id: Some(rect.leaf_id),
            zone: DropZone::Center,
            preview_rect: (px, py, pw, ph),
        })
    } else {
        split(DropZone::Right).or_else(|| split(DropZone::Bottom))
    }
}

/// Like [`compute_viewport_drop_target`], but keeps `prev` while the pointer
/// is within a few px of where `prev` would still apply.
pub fn compute_with_hysteresis(
    rects: &[LayoutRect],
    ctx: &DropContext,
    x: f64,
    y: f64,
    prev: Option<ViewportDropTarget>,
) -> Option<ViewportDropTarget> {
    let next = compute_viewport_drop_target(rects, ctx, x, y);
    let Some(prev) = prev else {
        return next;
    };
    if next == Some(prev) {
        return next;
    }
    let h = HYSTERESIS;
    let near_prev = [(h, 0.0), (-h, 0.0), (0.0, h), (0.0, -h)]
        .into_iter()
        .any(|(dx, dy)| compute_viewport_drop_target(rects, ctx, x + dx, y + dy) == Some(prev));
    if near_prev {
        Some(prev)
    } else {
        next
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(leaf_id: u64, x: f32, y: f32, w: f32, h: f32) -> LayoutRect {
        LayoutRect {
            leaf_id,
            x,
            y,
            w,
            h,
            active: leaf_id == 1,
        }
    }

    fn two_pane_rects() -> Vec<LayoutRect> {
        vec![rect(1, 0.0, 0.0, 0.5, 1.0), rect(2, 0.5, 0.0, 0.5, 1.0)]
    }

    fn ctx(dragged_leaf_id: Option<u64>) -> DropContext {
        DropContext {
            width: 1000.0,
            height: 600.0,
            dragged_leaf_id,
            dock_only: false,
            min_pane_w: 0.0,
            min_pane_h: 0.0,
        }
    }

    #[test]
    fn outer_root_edges_trigger_when_multi_pane() {
        let rects = two_pane_rects();
        let t = compute_viewport_drop_target(&rects, &ctx(Some(2)), 10.0, 300.0).unwrap();
        assert_eq!(t.zone, DropZone::RootLeft);
        assert_eq!(t.leaf_id, None);
        assert_eq!(t.preview_rect, (0.0, 0.0, 1000.0 / 3.0, 600.0));

        let b = compute_viewport_drop_target(&rects, &ctx(None), 500.0, 590.0).unwrap();
        assert_eq!(b.zone, DropZone::RootBottom);
        assert_eq!(b.preview_rect, (0.0, 400.0, 1000.0, 200.0));
    }

    #[test]
    fn single_pane_centre_splits_right_for_tabs_and_foreign_panes() {
        let rects = vec![rect(1, 0.0, 0.0, 1.0, 1.0)];
        let t = compute_viewport_drop_target(&rects, &ctx(None), 500.0, 300.0).unwrap();
        assert_eq!(t.zone, DropZone::Right);
        assert_eq!(t.leaf_id, Some(1));
        assert_eq!(t.preview_rect, (500.0, 0.0, 500.0, 600.0));
    }

    #[test]
    fn pane_from_another_tab_never_offers_swap() {
        let rects = two_pane_rects();
        let t = compute_viewport_drop_target(&rects, &ctx(None), 750.0, 300.0).unwrap();
        assert_eq!(t.zone, DropZone::Right);
        assert_eq!(t.leaf_id, Some(2));
    }

    #[test]
    fn pane_drag_self_hover_returns_none_and_other_center_swaps() {
        let rects = two_pane_rects();
        assert!(compute_viewport_drop_target(&rects, &ctx(Some(1)), 250.0, 300.0).is_none());

        let swap = compute_viewport_drop_target(&rects, &ctx(Some(1)), 750.0, 300.0).unwrap();
        assert_eq!(swap.zone, DropZone::Center);
        assert_eq!(swap.leaf_id, Some(2));
        assert_eq!(swap.preview_rect, (500.0, 0.0, 500.0, 600.0));
    }

    #[test]
    fn inner_leaf_edges_and_corners_pick_closest_edge() {
        let rects = two_pane_rects();
        let top = compute_viewport_drop_target(&rects, &ctx(Some(1)), 750.0, 40.0).unwrap();
        assert_eq!(top.zone, DropZone::Top);
        assert_eq!(top.leaf_id, Some(2));
        assert_eq!(top.preview_rect, (500.0, 0.0, 500.0, 300.0));

        let left = compute_viewport_drop_target(&rects, &ctx(Some(1)), 540.0, 300.0).unwrap();
        assert_eq!(left.zone, DropZone::Left);
        assert_eq!(left.leaf_id, Some(2));
        assert_eq!(left.preview_rect, (500.0, 0.0, 250.0, 600.0));
    }

    #[test]
    fn pointer_in_gap_picks_nearest_pane() {
        // 8 px gap between the panes, as the real allocations have.
        let rects = vec![rect(1, 0.0, 0.0, 0.496, 1.0), rect(2, 0.504, 0.0, 0.496, 1.0)];
        let t = compute_viewport_drop_target(&rects, &ctx(None), 503.0, 300.0).unwrap();
        assert_eq!(t.leaf_id, Some(2));
        assert_eq!(t.zone, DropZone::Left);
    }

    #[test]
    fn zoomed_tab_only_docks_and_preview_matches_dock_share() {
        let rects = vec![rect(1, 0.0, 0.0, 1.0, 1.0)];
        let zoomed = DropContext {
            dock_only: true,
            ..ctx(None)
        };
        let left = compute_viewport_drop_target(&rects, &zoomed, 60.0, 300.0).unwrap();
        assert_eq!(left.zone, DropZone::RootLeft);
        assert_eq!(left.leaf_id, None);
        assert_eq!(left.preview_rect, (0.0, 0.0, 1000.0 / 3.0, 600.0));

        let centre = compute_viewport_drop_target(&rects, &zoomed, 500.0, 300.0).unwrap();
        assert_eq!(centre.zone, DropZone::RootRight);

        let own = DropContext {
            dock_only: true,
            ..ctx(Some(1))
        };
        assert!(compute_viewport_drop_target(&rects, &own, 60.0, 300.0).is_none());
    }

    #[test]
    fn splits_that_would_leave_tiny_panes_are_not_offered() {
        let rects = vec![rect(1, 0.0, 0.0, 0.2, 1.0), rect(2, 0.2, 0.0, 0.8, 1.0)];
        let limited = DropContext {
            min_pane_w: 150.0,
            min_pane_h: 100.0,
            ..ctx(None)
        };
        // Pane 1 is 200 px wide: halving it leaves 100 px, under the limit,
        // so its left edge falls back to splitting it top/bottom.
        let t = compute_viewport_drop_target(&rects, &limited, 30.0, 300.0).unwrap();
        assert_eq!(t.leaf_id, Some(1));
        assert_eq!(t.zone, DropZone::Bottom);

        let none_fit = DropContext {
            min_pane_w: 150.0,
            min_pane_h: 400.0,
            ..ctx(None)
        };
        assert!(compute_viewport_drop_target(&rects, &none_fit, 100.0, 300.0).is_none());
    }

    #[test]
    fn hysteresis_keeps_zone_near_its_border() {
        let rects = two_pane_rects();
        let c = ctx(Some(1));
        // Left zone of pane 2 ends at 28% of its width: x = 640.
        let left = compute_viewport_drop_target(&rects, &c, 636.0, 300.0).unwrap();
        assert_eq!(left.zone, DropZone::Left);
        let held = compute_with_hysteresis(&rects, &c, 643.0, 300.0, Some(left)).unwrap();
        assert_eq!(held.zone, DropZone::Left);
        let moved = compute_with_hysteresis(&rects, &c, 660.0, 300.0, Some(left)).unwrap();
        assert_eq!(moved.zone, DropZone::Center);
    }
}
