use crate::pane::ZenPane;
use crate::session_store::{SavedLeaf, SavedOrientation, SavedSplitNode, SavedTab};
use gtk4::prelude::*;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_LEAF_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplitOrientation {
    Horizontal, // left | right
    Vertical,   // top / bottom
}

#[derive(Debug, Clone, PartialEq)]
pub struct LayoutRect {
    pub leaf_id: u64,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub active: bool,
}

#[derive(Debug, Clone)]
pub enum LayoutSkeleton {
    Leaf(u64),
    Branch {
        orientation: SplitOrientation,
        ratio: f64,
        first: Box<LayoutSkeleton>,
        second: Box<LayoutSkeleton>,
    },
}

impl LayoutSkeleton {
    pub fn compute_rects(&self, active_id: u64) -> Vec<LayoutRect> {
        let mut out = Vec::new();
        self.collect_rects(0.0, 0.0, 1.0, 1.0, active_id, &mut out);
        out
    }

    fn collect_rects(
        &self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        active_id: u64,
        out: &mut Vec<LayoutRect>,
    ) {
        match self {
            LayoutSkeleton::Leaf(id) => out.push(LayoutRect {
                leaf_id: *id,
                x,
                y,
                w,
                h,
                active: *id == active_id,
            }),
            LayoutSkeleton::Branch {
                orientation,
                ratio,
                first,
                second,
            } => {
                let r = (*ratio as f32).clamp(0.15, 0.85);
                match orientation {
                    SplitOrientation::Horizontal => {
                        let w1 = w * r;
                        first.collect_rects(x, y, w1, h, active_id, out);
                        second.collect_rects(x + w1, y, w - w1, h, active_id, out);
                    }
                    SplitOrientation::Vertical => {
                        let h1 = h * r;
                        first.collect_rects(x, y, w, h1, active_id, out);
                        second.collect_rects(x, y + h1, w, h - h1, active_id, out);
                    }
                }
            }
        }
    }
}

pub fn find_neighbor_in_direction(rects: &[LayoutRect], active_id: u64, dx: i32, dy: i32) -> Option<u64> {
    let cur = rects.iter().find(|r| r.leaf_id == active_id)?;
    let cx = cur.x + cur.w * 0.5;
    let cy = cur.y + cur.h * 0.5;

    let mut best: Option<(f32, u64)> = None;
    for r in rects {
        if r.leaf_id == active_id {
            continue;
        }
        let rx = r.x + r.w * 0.5;
        let ry = r.y + r.h * 0.5;

        let valid = if dx < 0 {
            r.x + r.w <= cur.x + 0.01 && overlaps(cur.y, cur.y + cur.h, r.y, r.y + r.h)
        } else if dx > 0 {
            r.x >= cur.x + cur.w - 0.01 && overlaps(cur.y, cur.y + cur.h, r.y, r.y + r.h)
        } else if dy < 0 {
            r.y + r.h <= cur.y + 0.01 && overlaps(cur.x, cur.x + cur.w, r.x, r.x + r.w)
        } else if dy > 0 {
            r.y >= cur.y + cur.h - 0.01 && overlaps(cur.x, cur.x + cur.w, r.x, r.x + r.w)
        } else {
            false
        };

        if !valid {
            continue;
        }
        let dist = (rx - cx).abs() + (ry - cy).abs();
        if best.is_none_or(|(bdist, _)| dist < bdist) {
            best = Some((dist, r.leaf_id));
        }
    }
    best.map(|(_, id)| id)
}

fn overlaps(a0: f32, a1: f32, b0: f32, b1: f32) -> bool {
    a0.max(b0) < a1.min(b1) - 0.001
}

enum SplitNode {
    Leaf {
        id: u64,
        pane: ZenPane,
    },
    Branch {
        orientation: SplitOrientation,
        ratio: Rc<RefCell<f64>>,
        first: Box<SplitNode>,
        second: Box<SplitNode>,
    },
}

impl SplitNode {
    fn to_skeleton(&self) -> LayoutSkeleton {
        match self {
            SplitNode::Leaf { id, .. } => LayoutSkeleton::Leaf(*id),
            SplitNode::Branch {
                orientation,
                ratio,
                first,
                second,
            } => LayoutSkeleton::Branch {
                orientation: *orientation,
                ratio: *ratio.borrow(),
                first: Box::new(first.to_skeleton()),
                second: Box::new(second.to_skeleton()),
            },
        }
    }

    fn count_leaves(&self) -> usize {
        match self {
            SplitNode::Leaf { .. } => 1,
            SplitNode::Branch { first, second, .. } => {
                first.count_leaves() + second.count_leaves()
            }
        }
    }

    fn collect_panes(&self, out: &mut Vec<(u64, ZenPane)>) {
        match self {
            SplitNode::Leaf { id, pane } => out.push((*id, pane.clone())),
            SplitNode::Branch { first, second, .. } => {
                first.collect_panes(out);
                second.collect_panes(out);
            }
        }
    }

    fn find_pane(&self, target_id: u64) -> Option<ZenPane> {
        match self {
            SplitNode::Leaf { id, pane } => (*id == target_id).then(|| pane.clone()),
            SplitNode::Branch { first, second, .. } => {
                first.find_pane(target_id).or_else(|| second.find_pane(target_id))
            }
        }
    }

    fn find_id_by_pane_ptr(&self, ptr: usize) -> Option<u64> {
        match self {
            SplitNode::Leaf { id, pane } => (pane.root.as_ptr() as usize == ptr).then_some(*id),
            SplitNode::Branch { first, second, .. } => first
                .find_id_by_pane_ptr(ptr)
                .or_else(|| second.find_id_by_pane_ptr(ptr)),
        }
    }

    fn split_leaf(
        &mut self,
        target_id: u64,
        orientation: SplitOrientation,
        new_id: u64,
        new_pane: ZenPane,
    ) -> bool {
        match self {
            SplitNode::Leaf { id, pane } => {
                if *id != target_id {
                    return false;
                }
                let old_leaf = SplitNode::Leaf {
                    id: *id,
                    pane: pane.clone(),
                };
                let new_leaf = SplitNode::Leaf {
                    id: new_id,
                    pane: new_pane,
                };
                *self = SplitNode::Branch {
                    orientation,
                    ratio: Rc::new(RefCell::new(0.5)),
                    first: Box::new(old_leaf),
                    second: Box::new(new_leaf),
                };
                true
            }
            SplitNode::Branch { first, second, .. } => {
                first.split_leaf(target_id, orientation, new_id, new_pane.clone())
                    || second.split_leaf(target_id, orientation, new_id, new_pane)
            }
        }
    }

    fn adjust_parent_ratio(&mut self, target_id: u64, dx: i32, dy: i32) -> bool {
        match self {
            SplitNode::Leaf { .. } => false,
            SplitNode::Branch {
                orientation,
                ratio,
                first,
                second,
            } => {
                if first.adjust_parent_ratio(target_id, dx, dy)
                    || second.adjust_parent_ratio(target_id, dx, dy)
                {
                    return true;
                }
                let in_first = first.find_pane(target_id).is_some();
                let in_second = second.find_pane(target_id).is_some();
                if !in_first && !in_second {
                    return false;
                }
                let delta = match orientation {
                    SplitOrientation::Horizontal if dx != 0 => (dx as f64) * 0.04,
                    SplitOrientation::Vertical if dy != 0 => (dy as f64) * 0.04,
                    _ => return false,
                };
                let mut r = ratio.borrow_mut();
                *r = (*r + delta).clamp(0.15, 0.85);
                true
            }
        }
    }
}

/// Removes `target_id` from `node_opt`, returning `(removed, next_focus_id)`.
fn remove_leaf(node: SplitNode, target_id: u64) -> (Option<SplitNode>, bool, Option<u64>) {
    match node {
        SplitNode::Leaf { id, pane } => {
            if id == target_id {
                (None, true, None)
            } else {
                (Some(SplitNode::Leaf { id, pane }), false, None)
            }
        }
        SplitNode::Branch {
            orientation,
            ratio,
            first,
            second,
        } => {
            if let SplitNode::Leaf { id, .. } = &*first {
                if *id == target_id {
                    let mut remaining = Vec::new();
                    second.collect_panes(&mut remaining);
                    let next_id = remaining.first().map(|(i, _)| *i);
                    return (Some(*second), true, next_id);
                }
            }
            if let SplitNode::Leaf { id, .. } = &*second {
                if *id == target_id {
                    let mut remaining = Vec::new();
                    first.collect_panes(&mut remaining);
                    let next_id = remaining.last().map(|(i, _)| *i);
                    return (Some(*first), true, next_id);
                }
            }

            let (new_first, rem1, next1) = remove_leaf(*first, target_id);
            if rem1 {
                let first_box = Box::new(new_first.expect("branch child cannot be None here"));
                return (
                    Some(SplitNode::Branch {
                        orientation,
                        ratio,
                        first: first_box,
                        second,
                    }),
                    true,
                    next1,
                );
            }
            let (new_second, rem2, next2) = remove_leaf(*second, target_id);
            let first_box = Box::new(new_first.expect("unchanged first"));
            if rem2 {
                let second_box = Box::new(new_second.expect("branch child cannot be None here"));
                return (
                    Some(SplitNode::Branch {
                        orientation,
                        ratio,
                        first: first_box,
                        second: second_box,
                    }),
                    true,
                    next2,
                );
            }
            (
                Some(SplitNode::Branch {
                    orientation,
                    ratio,
                    first: first_box,
                    second: Box::new(new_second.expect("unchanged second")),
                }),
                false,
                None,
            )
        }
    }
}

struct TreeInner {
    tree: Option<SplitNode>,
    active_id: u64,
    zoomed: bool,
    on_structure_changed: Option<Box<dyn Fn()>>,
}

#[derive(Clone)]
pub struct ZenSplitTree {
    pub root: gtk4::Box,
    inner: Rc<RefCell<TreeInner>>,
}

impl ZenSplitTree {
    pub fn new(initial_pane: ZenPane) -> Self {
        let root = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        root.set_hexpand(true);
        root.set_vexpand(true);

        let id = NEXT_LEAF_ID.fetch_add(1, Ordering::Relaxed);
        initial_pane.set_pane_focused(true);

        let st = Self {
            root,
            inner: Rc::new(RefCell::new(TreeInner {
                tree: Some(SplitNode::Leaf {
                    id,
                    pane: initial_pane,
                }),
                active_id: id,
                zoomed: false,
                on_structure_changed: None,
            })),
        };
        st.rebuild_widgets();
        st
    }

    pub fn set_on_structure_changed<F: Fn() + 'static>(&self, cb: F) {
        self.inner.borrow_mut().on_structure_changed = Some(Box::new(cb));
    }

    pub fn active_pane(&self) -> Option<ZenPane> {
        let guard = self.inner.borrow();
        guard.tree.as_ref()?.find_pane(guard.active_id)
    }

    pub fn all_panes(&self) -> Vec<ZenPane> {
        let mut out = Vec::new();
        if let Some(tree) = &self.inner.borrow().tree {
            tree.collect_panes(&mut out);
        }
        out.into_iter().map(|(_, p)| p).collect()
    }

    pub fn pane_count(&self) -> usize {
        self.inner
            .borrow()
            .tree
            .as_ref()
            .map(SplitNode::count_leaves)
            .unwrap_or(0)
    }

    pub fn is_zoomed(&self) -> bool {
        self.inner.borrow().zoomed
    }

    pub fn active_index_and_total(&self) -> (usize, usize) {
        let guard = self.inner.borrow();
        let mut panes = Vec::new();
        if let Some(tree) = &guard.tree {
            tree.collect_panes(&mut panes);
        }
        let total = panes.len().max(1);
        let idx = panes
            .iter()
            .position(|(id, _)| *id == guard.active_id)
            .map(|i| i + 1)
            .unwrap_or(1);
        (idx, total)
    }

    pub fn layout_rects(&self) -> Vec<LayoutRect> {
        let guard = self.inner.borrow();
        guard
            .tree
            .as_ref()
            .map(|t| t.to_skeleton().compute_rects(guard.active_id))
            .unwrap_or_default()
    }

    pub fn split_active(&self, orientation: SplitOrientation, new_pane: ZenPane) {
        let new_id = NEXT_LEAF_ID.fetch_add(1, Ordering::Relaxed);
        {
            let mut guard = self.inner.borrow_mut();
            let target = guard.active_id;
            if let Some(tree) = &mut guard.tree {
                tree.split_leaf(target, orientation, new_id, new_pane.clone());
            }
            guard.active_id = new_id;
            guard.zoomed = false;
        }
        self.sync_pane_focus();
        self.rebuild_widgets();
        self.emit_changed();
        new_pane.grab_terminal_focus();
    }

    /// Closes the active pane. Returns `true` if the last pane in this tab closed.
    pub fn close_active(&self) -> bool {
        let id = self.inner.borrow().active_id;
        self.close_by_leaf_id(id)
    }

    pub fn close_pane(&self, pane: &ZenPane) -> bool {
        let ptr = pane.root.as_ptr() as usize;
        let id_opt = self
            .inner
            .borrow()
            .tree
            .as_ref()
            .and_then(|t| t.find_id_by_pane_ptr(ptr));
        if let Some(id) = id_opt {
            self.close_by_leaf_id(id)
        } else {
            false
        }
    }

    fn close_by_leaf_id(&self, target_id: u64) -> bool {
        let empty = {
            let mut guard = self.inner.borrow_mut();
            let Some(tree) = guard.tree.take() else {
                return true;
            };
            let (next_tree, _removed, next_focus) = remove_leaf(tree, target_id);
            guard.tree = next_tree;
            if let Some(nf) = next_focus {
                guard.active_id = nf;
            }
            if guard.tree.as_ref().is_some_and(|t| t.count_leaves() <= 1) {
                guard.zoomed = false;
            }
            guard.tree.is_none()
        };
        if empty {
            return true;
        }
        self.sync_pane_focus();
        self.rebuild_widgets();
        self.emit_changed();
        if let Some(p) = self.active_pane() {
            p.grab_terminal_focus();
        }
        false
    }

    pub fn focus_pane(&self, pane: &ZenPane) {
        let ptr = pane.root.as_ptr() as usize;
        let changed = {
            let mut guard = self.inner.borrow_mut();
            let found = guard.tree.as_ref().and_then(|t| t.find_id_by_pane_ptr(ptr));
            if let Some(id) = found {
                if guard.active_id != id {
                    guard.active_id = id;
                    true
                } else {
                    false
                }
            } else {
                false
            }
        };
        if changed {
            self.sync_pane_focus();
            self.emit_changed();
        }
    }

    pub fn focus_direction(&self, dx: i32, dy: i32) -> bool {
        let rects = self.layout_rects();
        let active_id = self.inner.borrow().active_id;
        let Some(next_id) = find_neighbor_in_direction(&rects, active_id, dx, dy) else {
            return false;
        };
        self.inner.borrow_mut().active_id = next_id;
        self.sync_pane_focus();
        self.emit_changed();
        if let Some(p) = self.active_pane() {
            p.grab_terminal_focus();
        }
        true
    }

    pub fn resize_active(&self, dx: i32, dy: i32) {
        let changed = {
            let mut guard = self.inner.borrow_mut();
            let target = guard.active_id;
            guard
                .tree
                .as_mut()
                .is_some_and(|t| t.adjust_parent_ratio(target, dx, dy))
        };
        if changed {
            self.rebuild_widgets();
        }
    }

    pub fn toggle_zoom(&self) -> (bool, usize, usize) {
        {
            let mut guard = self.inner.borrow_mut();
            let count = guard.tree.as_ref().map(SplitNode::count_leaves).unwrap_or(1);
            if count <= 1 {
                guard.zoomed = false;
            } else {
                guard.zoomed = !guard.zoomed;
            }
        }
        self.rebuild_widgets();
        self.emit_changed();
        if let Some(p) = self.active_pane() {
            p.grab_terminal_focus();
        }
        let (idx, total) = self.active_index_and_total();
        (self.is_zoomed(), idx, total)
    }

    pub fn sync_pane_focus(&self) {
        let guard = self.inner.borrow();
        let active_id = guard.active_id;
        let mut panes = Vec::new();
        if let Some(tree) = &guard.tree {
            tree.collect_panes(&mut panes);
        }
        drop(guard);
        for (id, pane) in panes {
            pane.set_pane_focused(id == active_id);
        }
    }

    fn emit_changed(&self) {
        if let Some(cb) = &self.inner.borrow().on_structure_changed {
            cb();
        }
    }

    fn rebuild_widgets(&self) {
        // Detach all pane roots before clearing containers
        for p in self.all_panes() {
            if p.root.parent().is_some() {
                p.root.unparent();
            }
        }
        while let Some(child) = self.root.first_child() {
            self.root.remove(&child);
        }

        let guard = self.inner.borrow();
        let Some(tree) = &guard.tree else {
            return;
        };

        if guard.zoomed {
            if let Some(active) = tree.find_pane(guard.active_id) {
                self.root.append(&active.root);
            }
            return;
        }

        let widget = build_split_widget(tree);
        self.root.append(&widget);
    }

    pub fn to_saved_tab(&self) -> SavedTab {
        let guard = self.inner.borrow();
        let active_id = guard.active_id;
        let mut active_leaf_index = 0usize;
        let mut leaf_counter = 0usize;
        let root = guard
            .tree
            .as_ref()
            .map(|n| save_split_node(n, active_id, &mut leaf_counter, &mut active_leaf_index))
            .unwrap_or_else(|| SavedSplitNode::Leaf(SavedLeaf::default()));
        SavedTab {
            active_leaf_index,
            root,
        }
    }

    pub fn from_saved_tab<F>(saved: &SavedTab, spawn_leaf: &mut F) -> Option<Self>
    where
        F: FnMut(&SavedLeaf) -> Option<ZenPane>,
    {
        let mut leaf_ids = Vec::new();
        let tree = restore_split_node(&saved.root, spawn_leaf, &mut leaf_ids)?;
        let active_id = leaf_ids
            .get(saved.active_leaf_index)
            .copied()
            .or_else(|| leaf_ids.first().copied())?;

        let root = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        root.set_hexpand(true);
        root.set_vexpand(true);

        let st = Self {
            root,
            inner: Rc::new(RefCell::new(TreeInner {
                tree: Some(tree),
                active_id,
                zoomed: false,
                on_structure_changed: None,
            })),
        };
        st.sync_pane_focus();
        st.rebuild_widgets();
        Some(st)
    }
}

fn save_split_node(
    node: &SplitNode,
    active_id: u64,
    leaf_counter: &mut usize,
    active_leaf_index: &mut usize,
) -> SavedSplitNode {
    match node {
        SplitNode::Leaf { id, pane } => {
            if *id == active_id {
                *active_leaf_index = *leaf_counter;
            }
            *leaf_counter += 1;
            let (program, args) = match pane.program_override() {
                Some((p, a)) => (Some(p.to_string_lossy().into_owned()), a),
                None => (None, Vec::new()),
            };
            SavedSplitNode::Leaf(SavedLeaf {
                cwd: pane.cwd().map(|p| p.to_string_lossy().into_owned()),
                custom_title: pane.custom_title(),
                program,
                args,
            })
        }
        SplitNode::Branch {
            orientation,
            ratio,
            first,
            second,
        } => SavedSplitNode::Branch {
            orientation: match orientation {
                SplitOrientation::Horizontal => SavedOrientation::Horizontal,
                SplitOrientation::Vertical => SavedOrientation::Vertical,
            },
            ratio: *ratio.borrow(),
            first: Box::new(save_split_node(first, active_id, leaf_counter, active_leaf_index)),
            second: Box::new(save_split_node(
                second,
                active_id,
                leaf_counter,
                active_leaf_index,
            )),
        },
    }
}

fn restore_split_node<F>(
    saved: &SavedSplitNode,
    spawn_leaf: &mut F,
    leaf_ids: &mut Vec<u64>,
) -> Option<SplitNode>
where
    F: FnMut(&SavedLeaf) -> Option<ZenPane>,
{
    match saved {
        SavedSplitNode::Leaf(leaf) => {
            let pane = spawn_leaf(leaf)?;
            let id = NEXT_LEAF_ID.fetch_add(1, Ordering::Relaxed);
            leaf_ids.push(id);
            Some(SplitNode::Leaf { id, pane })
        }
        SavedSplitNode::Branch {
            orientation,
            ratio,
            first,
            second,
        } => {
            let first_node = restore_split_node(first, spawn_leaf, leaf_ids);
            let second_node = restore_split_node(second, spawn_leaf, leaf_ids);
            match (first_node, second_node) {
                (Some(f), Some(s)) => Some(SplitNode::Branch {
                    orientation: match orientation {
                        SavedOrientation::Horizontal => SplitOrientation::Horizontal,
                        SavedOrientation::Vertical => SplitOrientation::Vertical,
                    },
                    ratio: Rc::new(RefCell::new((*ratio).clamp(0.15, 0.85))),
                    first: Box::new(f),
                    second: Box::new(s),
                }),
                (Some(only), None) | (None, Some(only)) => Some(only),
                (None, None) => None,
            }
        }
    }
}

fn build_split_widget(node: &SplitNode) -> gtk4::Widget {
    match node {
        SplitNode::Leaf { pane, .. } => pane.root.clone().upcast(),
        SplitNode::Branch {
            orientation,
            ratio,
            first,
            second,
        } => {
            let gtk_ori = match orientation {
                SplitOrientation::Horizontal => gtk4::Orientation::Horizontal,
                SplitOrientation::Vertical => gtk4::Orientation::Vertical,
            };
            let paned = gtk4::Paned::new(gtk_ori);
            paned.add_css_class("zen-split");
            paned.set_hexpand(true);
            paned.set_vexpand(true);
            paned.set_resize_start_child(true);
            paned.set_resize_end_child(true);
            paned.set_shrink_start_child(false);
            paned.set_shrink_end_child(false);

            let c1 = build_split_widget(first);
            let c2 = build_split_widget(second);
            paned.set_start_child(Some(&c1));
            paned.set_end_child(Some(&c2));

            let ratio_rc = Rc::clone(ratio);
            let paned_weak = paned.downgrade();
            let syncing = Rc::new(RefCell::new(false));
            let syncing_resize = Rc::clone(&syncing);

            // Sync position when size changes
            let ratio_for_tick = Rc::clone(&ratio_rc);
            paned.connect_map(move |p| {
                let p_weak = p.downgrade();
                let r_rc = Rc::clone(&ratio_for_tick);
                let s_rc = Rc::clone(&syncing_resize);
                gtk4::glib::idle_add_local_once(move || {
                    if let Some(p) = p_weak.upgrade() {
                        let total = match p.orientation() {
                            gtk4::Orientation::Horizontal => p.width(),
                            _ => p.height(),
                        };
                        if total > 0 {
                            *s_rc.borrow_mut() = true;
                            let pos = ((total as f64 * *r_rc.borrow()) / 4.0).round() as i32 * 4;
                            p.set_position(pos);
                            *s_rc.borrow_mut() = false;
                        }
                    }
                });
            });

            let syncing_pos = Rc::clone(&syncing);
            paned.connect_position_notify(move |p| {
                if *syncing_pos.borrow() {
                    return;
                }
                if let Some(p2) = paned_weak.upgrade() {
                    let total = match p2.orientation() {
                        gtk4::Orientation::Horizontal => p2.width(),
                        _ => p2.height(),
                    };
                    if total > 20 {
                        *ratio_rc.borrow_mut() = (p.position() as f64 / total as f64).clamp(0.15, 0.85);
                    }
                }
            });

            paned.upcast()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computes_layout_rects_and_finds_directional_neighbors() {
        let sk = LayoutSkeleton::Branch {
            orientation: SplitOrientation::Horizontal,
            ratio: 0.5,
            first: Box::new(LayoutSkeleton::Leaf(1)),
            second: Box::new(LayoutSkeleton::Branch {
                orientation: SplitOrientation::Vertical,
                ratio: 0.5,
                first: Box::new(LayoutSkeleton::Leaf(2)),
                second: Box::new(LayoutSkeleton::Leaf(3)),
            }),
        };
        let rects = sk.compute_rects(1);
        assert_eq!(rects.len(), 3);
        assert_eq!(find_neighbor_in_direction(&rects, 1, 1, 0), Some(2));
        assert_eq!(find_neighbor_in_direction(&rects, 2, 0, 1), Some(3));
        assert_eq!(find_neighbor_in_direction(&rects, 3, -1, 0), Some(1));
        assert_eq!(find_neighbor_in_direction(&rects, 1, -1, 0), None);
    }
}
