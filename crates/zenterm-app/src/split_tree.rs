use crate::drag::{DropZone, DOCK_FRACTION};
use crate::pane::ZenPane;
use crate::session_store::{SavedLeaf, SavedOrientation, SavedSplitNode, SavedTab};
use gtk4::prelude::*;
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_LEAF_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplitOrientation {
    Horizontal, // left | right
    Vertical,   // top / bottom
}

impl SplitOrientation {
    pub fn flipped(self) -> Self {
        match self {
            SplitOrientation::Horizontal => SplitOrientation::Vertical,
            SplitOrientation::Vertical => SplitOrientation::Horizontal,
        }
    }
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
    #[cfg(test)]
    pub fn span_weight(&self, orientation: SplitOrientation) -> usize {
        match self {
            LayoutSkeleton::Leaf(_) => 1,
            LayoutSkeleton::Branch {
                orientation: branch_ori,
                first,
                second,
                ..
            } => {
                if *branch_ori == orientation {
                    first.span_weight(orientation) + second.span_weight(orientation)
                } else {
                    first.span_weight(orientation).max(second.span_weight(orientation))
                }
            }
        }
    }

    #[cfg(test)]
    pub fn equalize(&mut self) {
        if let LayoutSkeleton::Branch {
            orientation,
            ratio,
            first,
            second,
        } = self
        {
            let w1 = first.span_weight(*orientation) as f64;
            let w2 = second.span_weight(*orientation) as f64;
            *ratio = (w1 / (w1 + w2)).clamp(0.15, 0.85);
            first.equalize();
            second.equalize();
        }
    }

    /// Same panes in the same arrangement, ignoring split ratios.
    fn same_shape(&self, other: &Self) -> bool {
        match (self, other) {
            (LayoutSkeleton::Leaf(a), LayoutSkeleton::Leaf(b)) => a == b,
            (
                LayoutSkeleton::Branch {
                    orientation: o1,
                    first: f1,
                    second: s1,
                    ..
                },
                LayoutSkeleton::Branch {
                    orientation: o2,
                    first: f2,
                    second: s2,
                    ..
                },
            ) => o1 == o2 && f1.same_shape(f2) && s1.same_shape(s2),
            _ => false,
        }
    }

    /// This layout without leaf `id`; its sibling takes the parent's place.
    fn without_leaf(self, id: u64) -> Option<Self> {
        match self {
            LayoutSkeleton::Leaf(l) => (l != id).then_some(LayoutSkeleton::Leaf(l)),
            LayoutSkeleton::Branch {
                orientation,
                ratio,
                first,
                second,
            } => match (first.without_leaf(id), second.without_leaf(id)) {
                (Some(f), Some(s)) => Some(LayoutSkeleton::Branch {
                    orientation,
                    ratio,
                    first: Box::new(f),
                    second: Box::new(s),
                }),
                (Some(only), None) | (None, Some(only)) => Some(only),
                (None, None) => None,
            },
        }
    }

    /// This layout with leaf `target` split to hold leaf `id`.
    fn with_leaf_at(self, target: u64, orientation: SplitOrientation, put_first: bool, id: u64) -> Self {
        match self {
            LayoutSkeleton::Leaf(l) if l == target => {
                let (first, second) = if put_first {
                    (LayoutSkeleton::Leaf(id), LayoutSkeleton::Leaf(l))
                } else {
                    (LayoutSkeleton::Leaf(l), LayoutSkeleton::Leaf(id))
                };
                LayoutSkeleton::Branch {
                    orientation,
                    ratio: 0.5,
                    first: Box::new(first),
                    second: Box::new(second),
                }
            }
            LayoutSkeleton::Leaf(l) => LayoutSkeleton::Leaf(l),
            LayoutSkeleton::Branch {
                orientation: o,
                ratio,
                first,
                second,
            } => LayoutSkeleton::Branch {
                orientation: o,
                ratio,
                first: Box::new(first.with_leaf_at(target, orientation, put_first, id)),
                second: Box::new(second.with_leaf_at(target, orientation, put_first, id)),
            },
        }
    }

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

pub(crate) fn detach_from_parent(widget: &impl IsA<gtk4::Widget>) {
    let w = widget.as_ref();
    let Some(parent) = w.parent() else {
        return;
    };
    if let Ok(paned) = parent.clone().downcast::<gtk4::Paned>() {
        if paned.start_child().as_ref() == Some(w) {
            paned.set_start_child(None::<&gtk4::Widget>);
        } else if paned.end_child().as_ref() == Some(w) {
            paned.set_end_child(None::<&gtk4::Widget>);
        }
    } else if let Ok(bx) = parent.clone().downcast::<gtk4::Box>() {
        bx.remove(w);
    } else if let Ok(ov) = parent.downcast::<gtk4::Overlay>() {
        if ov.child().as_ref() == Some(w) {
            ov.set_child(None::<&gtk4::Widget>);
        } else {
            ov.remove_overlay(w);
        }
    } else {
        w.unparent();
    }
}

fn clear_container_tree(widget: &gtk4::Widget) {
    if let Ok(paned) = widget.clone().downcast::<gtk4::Paned>() {
        let c1 = paned.start_child();
        let c2 = paned.end_child();
        paned.set_start_child(None::<&gtk4::Widget>);
        paned.set_end_child(None::<&gtk4::Widget>);
        if let Some(c) = c1 {
            clear_container_tree(&c);
        }
        if let Some(c) = c2 {
            clear_container_tree(&c);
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

pub struct DetachedSubtree {
    node: SplitNode,
    active_id: u64,
}

impl DetachedSubtree {
    pub fn all_panes(&self) -> Vec<ZenPane> {
        let mut out = Vec::new();
        self.node.collect_panes(&mut out);
        out.into_iter().map(|(_, p)| p).collect()
    }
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

    fn insert_at_leaf(
        &mut self,
        target_id: u64,
        orientation: SplitOrientation,
        put_first: bool,
        subtree: SplitNode,
    ) -> Option<SplitNode> {
        match self {
            SplitNode::Leaf { id, pane } => {
                if *id != target_id {
                    return Some(subtree);
                }
                let existing = SplitNode::Leaf {
                    id: *id,
                    pane: pane.clone(),
                };
                let (first, second) = if put_first {
                    (Box::new(subtree), Box::new(existing))
                } else {
                    (Box::new(existing), Box::new(subtree))
                };
                *self = SplitNode::Branch {
                    orientation,
                    ratio: Rc::new(RefCell::new(0.5)),
                    first,
                    second,
                };
                None
            }
            SplitNode::Branch { first, second, .. } => {
                let rem = first.insert_at_leaf(target_id, orientation, put_first, subtree);
                if let Some(sub) = rem {
                    second.insert_at_leaf(target_id, orientation, put_first, sub)
                } else {
                    None
                }
            }
        }
    }

    fn extract_leaf_entry(&mut self, target_id: u64) -> Option<(u64, ZenPane)> {
        match self {
            SplitNode::Leaf { id, pane } => (*id == target_id).then(|| (*id, pane.clone())),
            SplitNode::Branch { first, second, .. } => first
                .extract_leaf_entry(target_id)
                .or_else(|| second.extract_leaf_entry(target_id)),
        }
    }

    fn replace_leaf_entry(&mut self, target_id: u64, new_id: u64, new_pane: ZenPane) -> Option<ZenPane> {
        match self {
            SplitNode::Leaf { id, pane } => {
                if *id == target_id {
                    *id = new_id;
                    *pane = new_pane;
                    None
                } else {
                    Some(new_pane)
                }
            }
            SplitNode::Branch { first, second, .. } => {
                let rem = first.replace_leaf_entry(target_id, new_id, new_pane);
                if let Some(p) = rem {
                    second.replace_leaf_entry(target_id, new_id, p)
                } else {
                    None
                }
            }
        }
    }

    fn span_weight(&self, orientation: SplitOrientation) -> usize {
        match self {
            SplitNode::Leaf { .. } => 1,
            SplitNode::Branch {
                orientation: branch_ori,
                first,
                second,
                ..
            } => {
                if *branch_ori == orientation {
                    first.span_weight(orientation) + second.span_weight(orientation)
                } else {
                    first.span_weight(orientation).max(second.span_weight(orientation))
                }
            }
        }
    }

    fn equalize_ratios(&mut self) {
        if let SplitNode::Branch {
            orientation,
            ratio,
            first,
            second,
        } = self
        {
            let w1 = first.span_weight(*orientation) as f64;
            let w2 = second.span_weight(*orientation) as f64;
            *ratio.borrow_mut() = (w1 / (w1 + w2)).clamp(0.15, 0.85);
            first.equalize_ratios();
            second.equalize_ratios();
        }
    }

    fn rotate_parent(&mut self, target_id: u64) -> bool {
        match self {
            SplitNode::Leaf { .. } => false,
            SplitNode::Branch {
                orientation,
                first,
                second,
                ..
            } => {
                if first.rotate_parent(target_id) || second.rotate_parent(target_id) {
                    return true;
                }
                if first.find_pane(target_id).is_some() || second.find_pane(target_id).is_some() {
                    *orientation = orientation.flipped();
                    return true;
                }
                false
            }
        }
    }
}

fn zone_to_split(zone: DropZone) -> (SplitOrientation, bool /* put_first */, bool /* is_root */) {
    match zone {
        DropZone::Left => (SplitOrientation::Horizontal, true, false),
        DropZone::Right | DropZone::Center => (SplitOrientation::Horizontal, false, false),
        DropZone::Top => (SplitOrientation::Vertical, true, false),
        DropZone::Bottom => (SplitOrientation::Vertical, false, false),
        DropZone::RootLeft => (SplitOrientation::Horizontal, true, true),
        DropZone::RootRight => (SplitOrientation::Horizontal, false, true),
        DropZone::RootTop => (SplitOrientation::Vertical, true, true),
        DropZone::RootBottom => (SplitOrientation::Vertical, false, true),
    }
}

/// Whether moving leaf `dragged` to `zone` of `target` (within the same
/// layout) changes the arrangement. Ratios don't count: a move that would
/// only reset a split's ratio is a no-op.
fn skeleton_move_changes_layout(
    before: &LayoutSkeleton,
    dragged: u64,
    target: Option<u64>,
    zone: DropZone,
) -> bool {
    if zone == DropZone::Center {
        return target.is_some_and(|t| t != dragged);
    }
    if target == Some(dragged) {
        return false;
    }
    let Some(rest) = before.clone().without_leaf(dragged) else {
        return false;
    };
    let (orientation, put_first, is_root) = zone_to_split(zone);
    let after = if is_root {
        let (first, second) = if put_first {
            (LayoutSkeleton::Leaf(dragged), rest)
        } else {
            (rest, LayoutSkeleton::Leaf(dragged))
        };
        LayoutSkeleton::Branch {
            orientation,
            ratio: 0.5,
            first: Box::new(first),
            second: Box::new(second),
        }
    } else {
        let Some(t) = target else {
            return true;
        };
        rest.with_leaf_at(t, orientation, put_first, dragged)
    };
    !after.same_shape(before)
}

/// `existing` with `node` placed at `zone` of leaf `target_leaf_id` (or of
/// `fallback_target` when that leaf is gone), or docked at the whole
/// layout's edge for the root zones.
fn place_node(
    existing: Option<SplitNode>,
    fallback_target: u64,
    target_leaf_id: Option<u64>,
    zone: DropZone,
    node: SplitNode,
) -> SplitNode {
    let (orientation, put_first, is_root) = zone_to_split(zone);
    let Some(mut existing) = existing else {
        return node;
    };
    if is_root {
        // The docked pane gets DOCK_FRACTION of the tab, as the drop preview shows.
        let (first, second, ratio) = if put_first {
            (node, existing, DOCK_FRACTION)
        } else {
            (existing, node, 1.0 - DOCK_FRACTION)
        };
        return SplitNode::Branch {
            orientation,
            ratio: Rc::new(RefCell::new(ratio)),
            first: Box::new(first),
            second: Box::new(second),
        };
    }
    let target = target_leaf_id.unwrap_or(fallback_target);
    if let Some(leftover) = existing.insert_at_leaf(target, orientation, put_first, node) {
        if let Some(leftover2) = existing.insert_at_leaf(fallback_target, orientation, put_first, leftover) {
            existing = SplitNode::Branch {
                orientation,
                ratio: Rc::new(RefCell::new(0.5)),
                first: Box::new(existing),
                second: Box::new(leftover2),
            };
        }
    }
    existing
}

fn build_linear_node(mut leaves: Vec<(u64, ZenPane)>, orientation: SplitOrientation) -> Option<SplitNode> {
    if leaves.is_empty() {
        return None;
    }
    if leaves.len() == 1 {
        let (id, pane) = leaves.remove(0);
        return Some(SplitNode::Leaf { id, pane });
    }
    let (id, pane) = leaves.remove(0);
    let first = SplitNode::Leaf { id, pane };
    let second = build_linear_node(leaves, orientation)?;
    Some(SplitNode::Branch {
        orientation,
        ratio: Rc::new(RefCell::new(0.5)),
        first: Box::new(first),
        second: Box::new(second),
    })
}

fn build_grid_node(mut leaves: Vec<(u64, ZenPane)>, orientation: SplitOrientation) -> Option<SplitNode> {
    if leaves.is_empty() {
        return None;
    }
    if leaves.len() == 1 {
        let (id, pane) = leaves.remove(0);
        return Some(SplitNode::Leaf { id, pane });
    }
    let mid = leaves.len() / 2;
    let right_leaves = leaves.split_off(mid);
    let first = build_grid_node(leaves, orientation.flipped())?;
    let second = build_grid_node(right_leaves, orientation.flipped())?;
    Some(SplitNode::Branch {
        orientation,
        ratio: Rc::new(RefCell::new(0.5)),
        first: Box::new(first),
        second: Box::new(second),
    })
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
    broadcast: bool,
    layout_cycle: u8,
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
                broadcast: false,
                layout_cycle: 0,
                on_structure_changed: None,
            })),
        };
        st.rebuild_widgets();
        st
    }

    /// Ends every pane still in this tree and drops the tree's callback. For a
    /// tab that is closing; panes that were moved elsewhere have already left.
    pub fn shutdown(&self) {
        let (node, cb) = {
            let mut guard = self.inner.borrow_mut();
            (guard.tree.take(), guard.on_structure_changed.take())
        };
        drop(cb);
        if let Some(node) = node {
            let mut panes = Vec::new();
            node.collect_panes(&mut panes);
            for (_, pane) in panes {
                detach_from_parent(&pane.root);
                pane.shutdown();
            }
        }
    }

    pub fn set_on_structure_changed<F: Fn() + 'static>(&self, cb: F) {
        self.inner.borrow_mut().on_structure_changed = Some(Box::new(cb));
    }

    pub fn active_pane(&self) -> Option<ZenPane> {
        let guard = self.inner.borrow();
        guard.tree.as_ref()?.find_pane(guard.active_id)
    }

    pub fn find_pane(&self, leaf_id: u64) -> Option<ZenPane> {
        self.inner.borrow().tree.as_ref().and_then(|t| t.find_pane(leaf_id))
    }

    pub fn all_panes(&self) -> Vec<ZenPane> {
        let mut out = Vec::new();
        if let Some(tree) = &self.inner.borrow().tree {
            tree.collect_panes(&mut out);
        }
        out.into_iter().map(|(_, p)| p).collect()
    }

    pub fn leaf_panes(&self) -> Vec<(u64, ZenPane)> {
        let mut out = Vec::new();
        if let Some(tree) = &self.inner.borrow().tree {
            tree.collect_panes(&mut out);
        }
        out
    }

    pub fn active_id(&self) -> u64 {
        self.inner.borrow().active_id
    }

    pub fn leaf_id_for_pane(&self, pane: &ZenPane) -> Option<u64> {
        let ptr = pane.root.as_ptr() as usize;
        self.inner
            .borrow()
            .tree
            .as_ref()
            .and_then(|t| t.find_id_by_pane_ptr(ptr))
    }

    pub fn focus_leaf_id(&self, leaf_id: u64) -> bool {
        let valid = {
            let mut guard = self.inner.borrow_mut();
            let exists = guard.tree.as_ref().is_some_and(|t| t.find_pane(leaf_id).is_some());
            if !exists {
                return false;
            }
            if guard.active_id != leaf_id {
                guard.active_id = leaf_id;
                true
            } else {
                false
            }
        };
        if valid {
            self.sync_pane_focus();
            if self.is_zoomed() {
                self.apply_zoom();
            }
            self.emit_changed();
        }
        if let Some(p) = self.active_pane() {
            p.grab_terminal_focus();
        }
        true
    }

    pub fn extract_leaf(&self, leaf_id: u64) -> Option<(ZenPane, bool)> {
        let pane = {
            let guard = self.inner.borrow();
            guard.tree.as_ref()?.find_pane(leaf_id)?
        };
        detach_from_parent(&pane.root);
        pane.set_on_user_input(None);
        pane.set_broadcast_style(false);
        let empty = {
            let mut guard = self.inner.borrow_mut();
            let tree = guard.tree.take()?;
            let (next_tree, removed, next_focus) = remove_leaf(tree, leaf_id);
            if !removed {
                guard.tree = next_tree;
                return None;
            }
            guard.tree = next_tree;
            if guard.active_id == leaf_id {
                if let Some(nf) = next_focus {
                    guard.active_id = nf;
                }
            }
            if guard.tree.as_ref().is_some_and(|t| t.count_leaves() <= 1) {
                guard.zoomed = false;
            }
            guard.tree.is_none()
        };
        if empty {
            while let Some(child) = self.root.first_child() {
                clear_container_tree(&child);
                self.root.remove(&child);
            }
            return Some((pane, true));
        }
        self.sync_pane_focus();
        self.rebuild_widgets();
        self.emit_changed();
        if let Some(p) = self.active_pane() {
            p.grab_terminal_focus();
        }
        Some((pane, false))
    }

    pub fn take_all_subtree(&self) -> Option<DetachedSubtree> {
        for p in self.all_panes() {
            detach_from_parent(&p.root);
            p.set_on_user_input(None);
            p.set_broadcast_style(false);
        }
        while let Some(child) = self.root.first_child() {
            clear_container_tree(&child);
            self.root.remove(&child);
        }
        let mut guard = self.inner.borrow_mut();
        let node = guard.tree.take()?;
        let active_id = guard.active_id;
        guard.zoomed = false;
        guard.broadcast = false;
        Some(DetachedSubtree { node, active_id })
    }

    pub fn extract_all_panes(&self) -> Vec<ZenPane> {
        let Some(sub) = self.take_all_subtree() else {
            return Vec::new();
        };
        sub.all_panes()
    }

    pub fn insert_pane(&self, target_leaf_id: Option<u64>, zone: DropZone, pane: ZenPane) -> u64 {
        let new_id = NEXT_LEAF_ID.fetch_add(1, Ordering::Relaxed);
        let subtree = DetachedSubtree {
            node: SplitNode::Leaf { id: new_id, pane },
            active_id: new_id,
        };
        self.insert_subtree(target_leaf_id, zone, subtree);
        new_id
    }

    pub fn insert_subtree(
        &self,
        target_leaf_id: Option<u64>,
        zone: DropZone,
        subtree: DetachedSubtree,
    ) {
        for p in subtree.all_panes() {
            detach_from_parent(&p.root);
        }
        let DetachedSubtree { node, active_id } = subtree;
        {
            let mut guard = self.inner.borrow_mut();
            let existing = guard.tree.take();
            let fallback = guard.active_id;
            guard.tree = Some(place_node(existing, fallback, target_leaf_id, zone, node));
            guard.active_id = active_id;
            guard.zoomed = false;
        }
        self.finish_structure_change();
    }

    /// After the model changed: sync focus flags, rebuild the widgets once,
    /// tell listeners, and focus the active pane.
    fn finish_structure_change(&self) {
        self.sync_pane_focus();
        self.rebuild_widgets();
        self.emit_changed();
        if let Some(p) = self.active_pane() {
            p.grab_terminal_focus();
        }
    }

    /// Turns broadcast input off; returns whether it was on.
    pub fn stop_broadcast(&self) -> bool {
        let was_on = std::mem::replace(&mut self.inner.borrow_mut().broadcast, false);
        if was_on {
            self.sync_broadcast_wiring();
        }
        was_on
    }

    pub fn swap_leaves(&self, id_a: u64, id_b: u64) -> bool {
        if id_a == id_b {
            return false;
        }
        let swapped = {
            let mut guard = self.inner.borrow_mut();
            let Some(tree) = guard.tree.as_mut() else {
                return false;
            };
            let Some((_, pane_a)) = tree.extract_leaf_entry(id_a) else {
                return false;
            };
            let Some((_, pane_b)) = tree.extract_leaf_entry(id_b) else {
                return false;
            };
            tree.replace_leaf_entry(id_a, id_b, pane_b);
            tree.replace_leaf_entry(id_b, id_a, pane_a);
            true
        };
        if swapped {
            self.sync_pane_focus();
            self.rebuild_widgets();
            self.emit_changed();
            if let Some(p) = self.active_pane() {
                p.grab_terminal_focus();
            }
        }
        swapped
    }

    /// Whether [`Self::move_leaf_within_tree`] with these arguments would
    /// change the layout (drop previews hide moves that wouldn't).
    pub fn move_changes_layout(&self, dragged_id: u64, target_id: Option<u64>, zone: DropZone) -> bool {
        let guard = self.inner.borrow();
        guard
            .tree
            .as_ref()
            .is_some_and(|t| skeleton_move_changes_layout(&t.to_skeleton(), dragged_id, target_id, zone))
    }

    /// Moves a leaf to `zone` of another leaf of this tree (or swaps the two
    /// for the centre). One model edit and one widget rebuild.
    pub fn move_leaf_within_tree(
        &self,
        dragged_id: u64,
        target_id: Option<u64>,
        zone: DropZone,
    ) -> bool {
        if zone == DropZone::Center {
            let Some(tid) = target_id else {
                return false;
            };
            return self.swap_leaves(dragged_id, tid);
        }
        if self.pane_count() <= 1 || !self.move_changes_layout(dragged_id, target_id, zone) {
            return false;
        }
        {
            let mut guard = self.inner.borrow_mut();
            let Some(pane) = guard.tree.as_ref().and_then(|t| t.find_pane(dragged_id)) else {
                return false;
            };
            let Some(tree) = guard.tree.take() else {
                return false;
            };
            let (rest, removed, next_focus) = remove_leaf(tree, dragged_id);
            if !removed {
                guard.tree = rest;
                return false;
            }
            if guard.active_id == dragged_id {
                if let Some(nf) = next_focus {
                    guard.active_id = nf;
                }
            }
            let fallback = guard.active_id;
            let leaf = SplitNode::Leaf {
                id: dragged_id,
                pane,
            };
            guard.tree = Some(place_node(rest, fallback, target_id, zone, leaf));
            guard.active_id = dragged_id;
            guard.zoomed = false;
        }
        self.finish_structure_change();
        true
    }

    pub fn swap_direction(&self, dx: i32, dy: i32) -> bool {
        let rects = self.layout_rects();
        let active_id = self.inner.borrow().active_id;
        let Some(neighbor) = find_neighbor_in_direction(&rects, active_id, dx, dy) else {
            return false;
        };
        self.swap_leaves(active_id, neighbor)
    }

    pub fn equalize_ratios(&self) {
        {
            let mut guard = self.inner.borrow_mut();
            if let Some(tree) = guard.tree.as_mut() {
                tree.equalize_ratios();
            }
        }
        self.rebuild_widgets();
        self.emit_changed();
    }

    pub fn rotate_active_split(&self) -> bool {
        let changed = {
            let mut guard = self.inner.borrow_mut();
            let active_id = guard.active_id;
            guard
                .tree
                .as_mut()
                .is_some_and(|t| t.rotate_parent(active_id))
        };
        if changed {
            self.rebuild_widgets();
            self.emit_changed();
            if let Some(p) = self.active_pane() {
                p.grab_terminal_focus();
            }
        }
        changed
    }

    pub fn cycle_layout(&self) -> &'static str {
        let label = {
            let mut guard = self.inner.borrow_mut();
            let Some(old_tree) = guard.tree.take() else {
                return "Single";
            };
            let mut leaves = Vec::new();
            old_tree.collect_panes(&mut leaves);
            if leaves.len() <= 1 {
                guard.tree = Some(old_tree);
                return "Single";
            }
            let max_modes = if leaves.len() >= 3 { 3 } else { 2 };
            guard.layout_cycle = (guard.layout_cycle + 1) % max_modes;
            let (mode_label, mut next) = match guard.layout_cycle {
                0 => ("Columns", build_linear_node(leaves, SplitOrientation::Horizontal)),
                1 => ("Rows", build_linear_node(leaves, SplitOrientation::Vertical)),
                _ => ("Grid", build_grid_node(leaves, SplitOrientation::Horizontal)),
            };
            if let Some(ref mut node) = next {
                node.equalize_ratios();
            }
            guard.tree = next;
            guard.zoomed = false;
            mode_label
        };
        self.sync_pane_focus();
        self.rebuild_widgets();
        self.emit_changed();
        if let Some(p) = self.active_pane() {
            p.grab_terminal_focus();
        }
        label
    }

    pub fn build_balanced_grid(panes: Vec<ZenPane>) -> Option<Self> {
        if panes.is_empty() {
            return None;
        }
        let leaves: Vec<(u64, ZenPane)> = panes
            .into_iter()
            .map(|p| {
                detach_from_parent(&p.root);
                (NEXT_LEAF_ID.fetch_add(1, Ordering::Relaxed), p)
            })
            .collect();
        let active_id = leaves[0].0;
        let mut node = build_grid_node(leaves, SplitOrientation::Horizontal)?;
        node.equalize_ratios();

        let root = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        root.set_hexpand(true);
        root.set_vexpand(true);
        let st = Self {
            root,
            inner: Rc::new(RefCell::new(TreeInner {
                tree: Some(node),
                active_id,
                zoomed: false,
                broadcast: false,
                layout_cycle: 2,
                on_structure_changed: None,
            })),
        };
        st.sync_pane_focus();
        st.rebuild_widgets();
        Some(st)
    }

    pub fn is_broadcast(&self) -> bool {
        self.inner.borrow().broadcast
    }

    pub fn toggle_broadcast(&self) -> (bool, usize) {
        let count = self.pane_count();
        {
            let mut guard = self.inner.borrow_mut();
            if count <= 1 {
                guard.broadcast = false;
            } else {
                guard.broadcast = !guard.broadcast;
            }
        }
        self.sync_broadcast_wiring();
        self.emit_changed();
        (self.is_broadcast(), count)
    }

    pub fn sync_broadcast_wiring(&self) {
        let panes = self.all_panes();
        let active = {
            let mut guard = self.inner.borrow_mut();
            if panes.len() <= 1 {
                guard.broadcast = false;
            }
            guard.broadcast
        };
        if active && panes.len() >= 2 {
            for p in &panes {
                let others: Vec<ZenPane> = panes
                    .iter()
                    .filter(|o| o.root != p.root)
                    .cloned()
                    .collect();
                p.set_on_user_input(Some(Rc::new(move |bytes| {
                    for o in &others {
                        o.write_raw_input(bytes);
                    }
                })));
                p.set_broadcast_style(true);
            }
        } else {
            for p in &panes {
                p.set_on_user_input(None);
                p.set_broadcast_style(false);
            }
        }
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

    /// Closes a pane. Returns `true` if the last pane in this tab closed.
    pub fn close_pane(&self, pane: &ZenPane) -> bool {
        let ptr = pane.root.as_ptr() as usize;
        let id_opt = self
            .inner
            .borrow()
            .tree
            .as_ref()
            .and_then(|t| t.find_id_by_pane_ptr(ptr));
        if let Some(id) = id_opt {
            self.close_leaf_id(id)
        } else {
            false
        }
    }

    /// Closes a pane. Returns `true` if it is the last one in this tab: it then
    /// stays in the tree, and closing the tab ends it (see [`Self::shutdown`]).
    pub fn close_leaf_id(&self, target_id: u64) -> bool {
        let closing = {
            let guard = self.inner.borrow();
            let Some(tree) = guard.tree.as_ref() else {
                return true;
            };
            let found = tree.find_pane(target_id);
            if found.is_some() && tree.count_leaves() <= 1 {
                return true;
            }
            found
        };
        let last = self.remove_leaf_id(target_id);
        if let Some(pane) = closing {
            detach_from_parent(&pane.root);
            pane.shutdown();
        }
        last
    }

    fn remove_leaf_id(&self, target_id: u64) -> bool {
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
        self.focus_leaf_id(next_id)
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
            if let (Some(tree), Some(widget)) = (&self.inner.borrow().tree, self.root.first_child()) {
                apply_ratios(tree, &widget);
            }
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
        self.apply_zoom();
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
        let all = self.all_panes();
        // Detach all pane roots before clearing containers
        for p in &all {
            detach_from_parent(&p.root);
        }
        while let Some(child) = self.root.first_child() {
            clear_container_tree(&child);
            self.root.remove(&child);
        }

        {
            let guard = self.inner.borrow();
            let Some(tree) = &guard.tree else {
                return;
            };
            let inner_weak = Rc::downgrade(&self.inner);
            let size = (self.root.width(), self.root.height());
            self.root.append(&build_split_widget(tree, &inner_weak, size));
        }
        self.apply_zoom();
        self.sync_broadcast_wiring();
    }

    /// Shows only the active pane while zoomed, else all of them. The others are
    /// hidden, not taken out of the window: putting a pane back means setting
    /// up its GL state again.
    fn apply_zoom(&self) {
        let ancestors = |pane: &ZenPane| {
            let top = self.root.clone().upcast::<gtk4::Widget>();
            std::iter::successors(Some(pane.root.clone().upcast::<gtk4::Widget>()), |w| w.parent())
                .take_while(move |w| *w != top)
        };
        let all = self.all_panes();
        for w in all.iter().flat_map(ancestors) {
            w.set_visible(true);
        }
        let zoomed = self.is_zoomed();
        if let Some(active) = self.active_pane().filter(|_| zoomed) {
            for w in ancestors(&active) {
                let Some(split) = w.parent().and_downcast::<gtk4::Paned>() else {
                    break;
                };
                for child in [split.start_child(), split.end_child()].into_iter().flatten() {
                    child.set_visible(child == w);
                }
            }
        }
        for p in &all {
            p.set_multi_pane(!zoomed && all.len() >= 2);
        }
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
                broadcast: false,
                layout_cycle: 0,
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

/// Width of a split's divider (`--zen-gap` in style.css) until it can be measured.
const SPLIT_HANDLE_PX: i32 = 6;

thread_local! {
    /// Set while zenterm moves a divider itself, as opposed to the user.
    static PLACING: Cell<bool> = const { Cell::new(false) };
}

fn place_divider(p: &gtk4::Paned, position: i32) {
    PLACING.set(true);
    p.set_position(position);
    PLACING.set(false);
}

/// Divider position for `ratio` of `total` px, on a 4 px grid. Equal halves
/// are exactly equal.
fn ratio_position(total: i32, ratio: f64) -> i32 {
    if ratio == 0.5 {
        return total / 2;
    }
    ((total as f64 * ratio) / 4.0).round() as i32 * 4
}

/// The space `p`'s two children share: its size without the divider.
fn paned_extent(p: &gtk4::Paned) -> i32 {
    let size = match p.orientation() {
        gtk4::Orientation::Horizontal => p.width(),
        _ => p.height(),
    };
    let mut child = p.first_child();
    while let Some(c) = child {
        if c.type_().name() == "GtkPanedHandle" {
            return size - c.measure(p.orientation(), -1).1;
        }
        child = c.next_sibling();
    }
    size
}

/// Whether (`x`, `y`) is on `p`'s own divider, not a nested split's.
fn on_own_divider(p: &gtk4::Paned, x: f64, y: f64) -> bool {
    p.pick(x, y, gtk4::PickFlags::DEFAULT).is_some_and(|w| {
        w.parent().as_ref() == Some(p.upcast_ref::<gtk4::Widget>())
            && w.type_().name() == "GtkPanedHandle"
    })
}

/// Puts the divider back at `ratio` on the next frame that has a size.
///
/// A tick callback runs before the frame's layout. Calling `set_position`
/// from a position notify instead would run it inside GTK's allocation,
/// which drops the relayout it queues, so a child GTK had just hidden (its
/// first guess puts the divider at the end when a pane reports no minimum
/// width) would stay hidden.
fn sync_ratio_next_frame(
    p: &gtk4::Paned,
    ratio: Rc<RefCell<f64>>,
    initialized: Rc<Cell<bool>>,
    pending: Rc<Cell<bool>>,
) {
    if pending.replace(true) {
        return;
    }
    p.add_tick_callback(move |p, _| {
        if !p.is_mapped() {
            // Hidden by a zoom. Showing it again syncs it.
            pending.set(false);
            return gtk4::glib::ControlFlow::Break;
        }
        let total = paned_extent(p);
        if total <= 0 {
            return gtk4::glib::ControlFlow::Continue;
        }
        pending.set(false);
        place_divider(p, ratio_position(total, *ratio.borrow()));
        initialized.set(true);
        gtk4::glib::ControlFlow::Break
    });
}

/// Moves the dividers of `widget`, built from `node`, whose ratio has changed.
fn apply_ratios(node: &SplitNode, widget: &gtk4::Widget) {
    let (SplitNode::Branch { ratio, first, second, .. }, Some(paned)) =
        (node, widget.downcast_ref::<gtk4::Paned>())
    else {
        return;
    };
    let position = ratio_position(paned_extent(paned), *ratio.borrow());
    // A dragged divider can be a little off the grid; leave it there.
    if (paned.position() - position).abs() > 2 {
        place_divider(paned, position);
    }
    for (node, child) in [(first, paned.start_child()), (second, paned.end_child())] {
        if let Some(child) = child {
            apply_ratios(node, &child);
        }
    }
}

/// `size` is the space the widget will get, when known (0 otherwise): splits
/// then start with their dividers in place instead of GTK's first guess.
fn build_split_widget(
    node: &SplitNode,
    inner_weak: &Weak<RefCell<TreeInner>>,
    size: (i32, i32),
) -> gtk4::Widget {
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

            let (w, h) = size;
            let total = match orientation {
                SplitOrientation::Horizontal => w,
                SplitOrientation::Vertical => h,
            } - SPLIT_HANDLE_PX;
            let preset = (total > 0).then(|| ratio_position(total, *ratio.borrow()));
            let (size1, size2) = match (preset, orientation) {
                (Some(pos), SplitOrientation::Horizontal) => ((pos, h), (w - pos - SPLIT_HANDLE_PX, h)),
                (Some(pos), SplitOrientation::Vertical) => ((w, pos), (w, h - pos - SPLIT_HANDLE_PX)),
                (None, _) => ((0, 0), (0, 0)),
            };
            let c1 = build_split_widget(first, inner_weak, size1);
            let c2 = build_split_widget(second, inner_weak, size2);
            paned.set_start_child(Some(&c1));
            paned.set_end_child(Some(&c2));
            if let Some(pos) = preset {
                // Set before the first allocation, GTK takes it as is.
                paned.set_position(pos);
            }

            let ratio_rc = Rc::clone(ratio);
            let paned_weak = paned.downgrade();
            let initialized = Rc::new(Cell::new(preset.is_some()));
            let sync_pending = Rc::new(Cell::new(false));

            // Re-apply the ratio whenever the split is shown again.
            let (r_map, i_map, p_map) = (
                Rc::clone(&ratio_rc),
                Rc::clone(&initialized),
                Rc::clone(&sync_pending),
            );
            paned.connect_map(move |p| {
                sync_ratio_next_frame(
                    p,
                    Rc::clone(&r_map),
                    Rc::clone(&i_map),
                    Rc::clone(&p_map),
                );
            });

            let ratio_pos = Rc::clone(&ratio_rc);
            let init_pos = Rc::clone(&initialized);
            let pending_pos = Rc::clone(&sync_pending);
            paned.connect_position_notify(move |p| {
                if PLACING.get() {
                    return;
                }
                if let Some(p2) = paned_weak.upgrade() {
                    let total = paned_extent(&p2);
                    if !init_pos.get() {
                        // GTK's own first guess: keep the ratio, not this.
                        sync_ratio_next_frame(
                            p,
                            Rc::clone(&ratio_pos),
                            Rc::clone(&init_pos),
                            Rc::clone(&pending_pos),
                        );
                        return;
                    }
                    if total > 40 {
                        let mid = total / 2;
                        if (p.position() - mid).abs() <= 10 {
                            if p.position() != mid {
                                place_divider(p, mid);
                            }
                            *ratio_pos.borrow_mut() = 0.5;
                            return;
                        }
                    }
                    if total > 20 {
                        *ratio_pos.borrow_mut() =
                            (p.position() as f64 / total as f64).clamp(0.15, 0.85);
                    }
                }
            });

            // Double-click divider resets split to 50/50. Capture phase, and
            // our own press counting: the paned's drag gesture claims every
            // press on the divider, which also resets GestureClick's count.
            let dbl_click = gtk4::GestureClick::new();
            dbl_click.set_button(1);
            dbl_click.set_propagation_phase(gtk4::PropagationPhase::Capture);
            let paned_dbl = paned.downgrade();
            let ratio_dbl = Rc::clone(&ratio_rc);
            let inner_dbl = inner_weak.clone();
            let last_press: Rc<Cell<Option<(u32, f64, f64)>>> = Rc::new(Cell::new(None));
            dbl_click.connect_pressed(move |g, _, x, y| {
                let Some(p) = paned_dbl.upgrade() else {
                    return;
                };
                if !on_own_divider(&p, x, y) {
                    last_press.set(None);
                    return;
                }
                let time = g.current_event_time();
                let (max_ms, max_px) = gtk4::Settings::default()
                    .map(|s| (s.gtk_double_click_time(), s.gtk_double_click_distance()))
                    .unwrap_or((400, 5));
                let is_double = last_press.get().is_some_and(|(t0, x0, y0)| {
                    time.wrapping_sub(t0) <= max_ms.max(0) as u32
                        && (x - x0).abs() <= max_px as f64
                        && (y - y0).abs() <= max_px as f64
                });
                if !is_double {
                    last_press.set(Some((time, x, y)));
                    return;
                }
                last_press.set(None);
                let total = paned_extent(&p);
                if total > 40 {
                    g.set_state(gtk4::EventSequenceState::Claimed);
                    place_divider(&p, total / 2);
                    *ratio_dbl.borrow_mut() = 0.5;
                    if let Some(rc) = inner_dbl.upgrade() {
                        if let Some(cb) = &rc.borrow().on_structure_changed {
                            cb();
                        }
                    }
                }
            });
            paned.add_controller(dbl_click);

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

    #[test]
    fn equalizes_nested_horizontal_chain_to_thirds() {
        let mut sk = LayoutSkeleton::Branch {
            orientation: SplitOrientation::Horizontal,
            ratio: 0.5,
            first: Box::new(LayoutSkeleton::Leaf(1)),
            second: Box::new(LayoutSkeleton::Branch {
                orientation: SplitOrientation::Horizontal,
                ratio: 0.5,
                first: Box::new(LayoutSkeleton::Leaf(2)),
                second: Box::new(LayoutSkeleton::Leaf(3)),
            }),
        };
        sk.equalize();
        let rects = sk.compute_rects(1);
        assert_eq!(rects.len(), 3);
        assert!((rects[0].w - 1.0 / 3.0).abs() < 0.01);
        assert!((rects[1].w - 1.0 / 3.0).abs() < 0.01);
        assert!((rects[2].w - 1.0 / 3.0).abs() < 0.01);
    }

    #[test]
    fn equalizes_2d_grid_to_quarters() {
        let mut sk = LayoutSkeleton::Branch {
            orientation: SplitOrientation::Horizontal,
            ratio: 0.25,
            first: Box::new(LayoutSkeleton::Branch {
                orientation: SplitOrientation::Vertical,
                ratio: 0.2,
                first: Box::new(LayoutSkeleton::Leaf(1)),
                second: Box::new(LayoutSkeleton::Leaf(2)),
            }),
            second: Box::new(LayoutSkeleton::Branch {
                orientation: SplitOrientation::Vertical,
                ratio: 0.8,
                first: Box::new(LayoutSkeleton::Leaf(3)),
                second: Box::new(LayoutSkeleton::Leaf(4)),
            }),
        };
        sk.equalize();
        let rects = sk.compute_rects(1);
        for r in rects {
            assert!((r.w - 0.5).abs() < 0.01);
            assert!((r.h - 0.5).abs() < 0.01);
        }
    }

    fn hsplit(a: LayoutSkeleton, b: LayoutSkeleton) -> LayoutSkeleton {
        LayoutSkeleton::Branch {
            orientation: SplitOrientation::Horizontal,
            ratio: 0.5,
            first: Box::new(a),
            second: Box::new(b),
        }
    }

    fn vsplit(a: LayoutSkeleton, b: LayoutSkeleton) -> LayoutSkeleton {
        LayoutSkeleton::Branch {
            orientation: SplitOrientation::Vertical,
            ratio: 0.5,
            first: Box::new(a),
            second: Box::new(b),
        }
    }

    use LayoutSkeleton::Leaf as L;

    #[test]
    fn moving_next_to_a_sibling_on_the_same_side_is_a_no_op() {
        // [1 | 2]: 1 is already left of 2.
        let sk = hsplit(L(1), L(2));
        assert!(!skeleton_move_changes_layout(&sk, 1, Some(2), DropZone::Left));
        assert!(skeleton_move_changes_layout(&sk, 1, Some(2), DropZone::Right));
        assert!(skeleton_move_changes_layout(&sk, 1, Some(2), DropZone::Top));
        assert!(skeleton_move_changes_layout(&sk, 1, Some(2), DropZone::Center));
        assert!(!skeleton_move_changes_layout(&sk, 1, Some(1), DropZone::Center));
    }

    #[test]
    fn docking_where_the_pane_already_is_is_a_no_op() {
        // [1 | (2 / 3)]
        let sk = hsplit(L(1), vsplit(L(2), L(3)));
        assert!(!skeleton_move_changes_layout(&sk, 1, None, DropZone::RootLeft));
        assert!(skeleton_move_changes_layout(&sk, 1, None, DropZone::RootRight));
        assert!(skeleton_move_changes_layout(&sk, 3, None, DropZone::RootBottom));
        // 3 is below 2 already.
        assert!(!skeleton_move_changes_layout(&sk, 3, Some(2), DropZone::Bottom));
        assert!(skeleton_move_changes_layout(&sk, 3, Some(1), DropZone::Bottom));
    }

    #[test]
    fn skeleton_leaf_removal_collapses_parent() {
        let sk = hsplit(L(1), vsplit(L(2), L(3)));
        let rest = sk.without_leaf(2).unwrap();
        assert!(rest.same_shape(&hsplit(L(1), L(3))));
        assert!(L(1).without_leaf(1).is_none());
    }
}
