//! The "safe triangle" for boxes that open on hover, such as submenus and the
//! tab card.
//!
//! The straight way from an item to its open box usually leads over other
//! items. As long as the pointer stays in the triangle between the point where
//! it left the item and the box, and keeps moving, it is on its way there: the
//! box stays open and the items in between do not react.

use gtk4::prelude::*;
use gtk4::{gdk, glib, graphene};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

/// A pointer that rests this long on the way is no longer going to the box.
const REST: Duration = Duration::from_millis(300);
/// How long the pointer has to be on an item before its submenu opens, or an
/// open one closes. Without it, submenus would flash while it passes by.
const PASS_BY: Duration = Duration::from_millis(80);
/// Movement this small has no clear direction.
const JITTER: f64 = 4.0;

type Point = (f64, f64);

/// The pointer's way from an item to its open box.
#[derive(Clone, Copy)]
struct Way {
    /// Where the pointer was last on the item
    from: Point,
    /// The closest it has come to the box since
    nearest: f64,
}

impl Way {
    fn starting_at(from: Point) -> Self {
        Self { from, nearest: f64::INFINITY }
    }

    /// Whether the pointer, now at `p`, is still going to `target`.
    fn leads_to(&mut self, target: &graphene::Rect, p: Point) -> bool {
        let gap = |p: f64, start: f32, len: f32| (start as f64 - p).max(p - (start + len) as f64).max(0.0);
        let distance = gap(p.0, target.x(), target.width()).hypot(gap(p.1, target.y(), target.height()));
        let turned_back = distance > self.nearest + JITTER;
        self.nearest = self.nearest.min(distance);
        !turned_back && on_the_way(self.from, target, p)
    }
}

/// Whether `p` lies between `from` and `target`, or in `target` itself.
fn on_the_way(from: Point, target: &graphene::Rect, p: Point) -> bool {
    if (p.0 - from.0).hypot(p.1 - from.1) <= JITTER {
        return true;
    }
    let (left, top) = (target.x() as f64, target.y() as f64);
    let (right, bottom) = (left + target.width() as f64, top + target.height() as f64);
    if (left..=right).contains(&p.0) && (top..=bottom).contains(&p.1) {
        return true;
    }
    let corners = [(left, top), (right, top), (right, bottom), (left, bottom)];
    (0..4).any(|i| in_triangle(p, from, corners[i], corners[(i + 1) % 4]))
}

fn in_triangle(p: Point, a: Point, b: Point, c: Point) -> bool {
    let side = |a: Point, b: Point| (b.0 - a.0) * (p.1 - a.1) - (b.1 - a.1) * (p.0 - a.0);
    let (ab, bc, ca) = (side(a, b), side(b, c), side(c, a));
    (ab >= 0.0 && bc >= 0.0 && ca >= 0.0) || (ab <= 0.0 && bc <= 0.0 && ca <= 0.0)
}

/// The visible part of an open popover, in coordinates of the surface it
/// belongs to.
fn popover_rect(popover: &gtk4::Popover) -> Option<graphene::Rect> {
    let popup = popover.surface()?.downcast::<gdk::Popup>().ok()?;
    let contents = popover.child()?.parent()?;
    let bounds = contents.compute_bounds(popover)?;
    let (dx, dy) = popover.surface_transform();
    Some(graphene::Rect::new(
        (popup.position_x() as f64 + dx) as f32 + bounds.x(),
        (popup.position_y() as f64 + dy) as f32 + bounds.y(),
        bounds.width(),
        bounds.height(),
    ))
}

/// Where the controller's current event happened, if it was on the surface of
/// `native` rather than on that of a popover inside it.
fn event_point(ctrl: &impl IsA<gtk4::EventController>, native: &impl IsA<gtk4::Native>) -> Option<Point> {
    let event = ctrl.current_event()?;
    (event.surface() == native.surface()).then(|| event.position())?
}

/// The area of `widget` in coordinates of the surface of `native`.
fn area(native: &(impl IsA<gtk4::Native> + IsA<gtk4::Widget>), widget: &gtk4::Widget) -> Option<graphene::Rect> {
    let (dx, dy) = native.surface_transform();
    Some(widget.compute_bounds(native)?.offset_r(dx as f32, dy as f32))
}

fn holds(native: &(impl IsA<gtk4::Native> + IsA<gtk4::Widget>), widget: &gtk4::Widget, p: Point) -> bool {
    area(native, widget)
        .is_some_and(|a| a.contains_point(&graphene::Point::new(p.0 as f32, p.1 as f32)))
}

fn center(native: &(impl IsA<gtk4::Native> + IsA<gtk4::Widget>), widget: &gtk4::Widget) -> Option<Point> {
    let center = area(native, widget)?.center();
    Some((center.x() as f64, center.y() as f64))
}

// ---------------------------------------------------------------------------
// Submenus
// ---------------------------------------------------------------------------

/// Gives every submenu of a menu built with `PopoverMenuFlags::NESTED` a safe
/// triangle.
///
/// GTK closes a submenu once the pointer has been on another item for a moment.
/// To prevent that, items with a submenu are always hidden from the pointer, and
/// the others while a submenu is open. What the pointer opens, closes and
/// highlights then only depends on where it is.
pub fn guard_submenus(menu: &gtk4::PopoverMenu) {
    guard(menu);
    close_on_press_outside(menu);
}

/// GTK (seen in 4.22) no longer closes a menu on a press elsewhere in the window
/// once one of its submenus has closed: the submenu took over the input grab, and
/// `menu` doesn't get it back. Such presses still arrive here.
fn close_on_press_outside(menu: &gtk4::PopoverMenu) {
    let press = gtk4::GestureClick::new();
    press.set_button(0);
    press.set_propagation_phase(gtk4::PropagationPhase::Capture);
    press.set_propagation_limit(gtk4::PropagationLimit::None);
    let menu_w = menu.downgrade();
    press.connect_pressed(move |press, _, _, _| {
        let (Some(menu), Some(event)) = (menu_w.upgrade(), press.current_event()) else {
            return;
        };
        // The pressed surface and those it belongs to: a submenu's menu, a menu's window
        let mut surfaces = std::iter::successors(event.surface(), |s| s.downcast_ref::<gdk::Popup>()?.parent());
        if !surfaces.any(|s| Some(s) == menu.surface()) {
            menu.popdown();
        }
    });
    menu.add_controller(press);
}

fn guard(menu: &gtk4::PopoverMenu) {
    let mut items = Vec::new();
    collect_items(menu.upcast_ref(), &mut items);
    let submenus: Vec<_> = items
        .iter()
        .filter_map(|item| Some((item.clone(), submenu_of(item)?)))
        .collect();
    if submenus.is_empty() {
        return;
    }

    let guard = Rc::new(MenuGuard {
        menu: menu.downgrade(),
        items: items.iter().map(|i| i.downgrade()).collect(),
        open: RefCell::new(None),
        way: Cell::new(None),
        last: Cell::new((0.0, 0.0)),
        timer: RefCell::new(None),
    });
    guard.let_items_react(true);
    for (item, submenu) in submenus {
        self::guard(&submenu);
        let g = Rc::clone(&guard);
        let item = item.downgrade();
        submenu.connect_map(move |submenu| g.submenu_opened(&item, submenu));
        let g = Rc::clone(&guard);
        submenu.connect_unmap(move |_| g.submenu_closed());

        // An open submenu grabs the input: `menu` is not told when the pointer
        // is there, while `submenu` also gets the events on `menu`.
        let motion = motion_everywhere();
        let g = Rc::clone(&guard);
        let submenu_w = submenu.downgrade();
        let pointer_at = move |ctrl: &gtk4::EventControllerMotion, _: f64, _: f64| {
            if submenu_w.upgrade().and_then(|s| event_point(ctrl, &s)).is_some() {
                g.pointer_in_submenu();
            }
        };
        motion.connect_enter(pointer_at.clone());
        motion.connect_motion(pointer_at);
        submenu.add_controller(motion);

        // GTK closes the whole menu on Left.
        let keys = gtk4::EventControllerKey::new();
        keys.set_propagation_phase(gtk4::PropagationPhase::Capture);
        let g = Rc::clone(&guard);
        keys.connect_key_pressed(move |_, key, _, _| match g.open_submenu() {
            Some((item, submenu)) if key == gdk::Key::Left => {
                submenu.set_visible(false);
                item.grab_focus();
                g.highlight(Some(&item));
                glib::Propagation::Stop
            }
            _ => glib::Propagation::Proceed,
        });
        submenu.add_controller(keys);
    }

    let motion = motion_everywhere();
    let g = Rc::clone(&guard);
    motion.connect_motion(move |ctrl, _, _| {
        match g.menu.upgrade().and_then(|m| event_point(ctrl, &m)) {
            Some(p) => g.pointer_moved(p),
            None => g.pointer_outside(),
        }
    });
    menu.add_controller(motion);

    // Clicks on hidden items
    let click = gtk4::GestureClick::new();
    click.set_propagation_phase(gtk4::PropagationPhase::Capture);
    click.set_propagation_limit(gtk4::PropagationLimit::None);
    click.connect_released(move |click, _, _, _| {
        let p = guard.menu.upgrade().and_then(|m| event_point(click, &m));
        if let Some(item) = p.and_then(|p| guard.item_at(p)).filter(|i| !i.can_target()) {
            guard.stop_timer();
            match submenu_of(&item) {
                Some(submenu) => open_submenu(&item, &submenu),
                None => {
                    item.activate();
                }
            }
        }
    });
    menu.add_controller(click);
}

/// Sees all pointer movement, also on surfaces inside or below the widget's.
fn motion_everywhere() -> gtk4::EventControllerMotion {
    let motion = gtk4::EventControllerMotion::new();
    motion.set_propagation_phase(gtk4::PropagationPhase::Capture);
    motion.set_propagation_limit(gtk4::PropagationLimit::None);
    motion
}

struct MenuGuard {
    menu: glib::WeakRef<gtk4::PopoverMenu>,
    items: Vec<glib::WeakRef<gtk4::Widget>>,
    /// The open submenu and the item it belongs to
    open: RefCell<Option<(glib::WeakRef<gtk4::Widget>, glib::WeakRef<gtk4::PopoverMenu>)>>,
    /// The pointer's way from that item, until it reaches the submenu
    way: Cell<Option<Way>>,
    /// Where the pointer was last on the menu
    last: Cell<Point>,
    /// Opens or closes a submenu
    timer: RefCell<Option<(Wait, glib::SourceId)>>,
}

/// What a guard's timer waits for
#[derive(Clone, PartialEq)]
enum Wait {
    /// The pointer stays on this item, which has a submenu.
    Open(gtk4::Widget),
    /// The pointer stays off the open submenu and its item.
    Leave,
    /// The pointer stops on its way to the submenu.
    Rest,
}

impl MenuGuard {
    fn submenu_opened(&self, item: &glib::WeakRef<gtk4::Widget>, submenu: &gtk4::PopoverMenu) {
        self.stop_timer();
        *self.open.borrow_mut() = Some((item.clone(), submenu.downgrade()));
        self.let_items_react(false);
        self.highlight(item.upgrade().as_ref());
    }

    fn submenu_closed(&self) {
        self.stop_timer();
        self.open.take();
        self.way.set(None);
        self.let_items_react(true);
    }

    /// The pointer moved to `p` on the menu itself.
    fn pointer_moved(self: &Rc<Self>, p: Point) {
        self.last.set(p);
        let under = self.item_at(p);
        let Some((item, submenu)) = self.open_submenu() else {
            self.highlight(under.as_ref());
            match under.filter(|item| submenu_of(item).is_some()) {
                Some(item) => {
                    self.way.set(Some(Way::starting_at(p)));
                    self.wait(Wait::Open(item));
                }
                None => self.stop_timer(),
            }
            return;
        };
        self.highlight(Some(&item));
        if under.as_ref() == Some(&item) {
            self.way.set(Some(Way::starting_at(p)));
            self.stop_timer();
            return;
        }
        let mut way = self.way.get();
        let going_there = match (&mut way, popover_rect(submenu.upcast_ref())) {
            (Some(way), Some(target)) => way.leads_to(&target, p),
            _ => false,
        };
        self.way.set(way);
        if going_there {
            self.stop_timer(); // It has not stopped yet.
            self.wait(Wait::Rest);
        } else if under.is_some() {
            self.wait(Wait::Leave);
        } else {
            self.stop_timer();
        }
    }

    fn pointer_in_submenu(&self) {
        self.way.set(None);
        self.pointer_outside();
    }

    /// The pointer is neither on the menu nor on its way to the submenu, which
    /// is no reason to close it.
    fn pointer_outside(&self) {
        self.stop_timer();
        self.highlight(self.open_submenu().map(|(item, _)| item).as_ref());
    }

    /// Starts to wait, unless it already waits for the same thing.
    fn wait(self: &Rc<Self>, wait: Wait) {
        if self.timer.borrow().as_ref().is_some_and(|(current, _)| *current == wait) {
            return;
        }
        self.stop_timer();
        let delay = if wait == Wait::Rest { REST } else { PASS_BY };
        let weak = Rc::downgrade(self);
        let timer = glib::timeout_add_local_once(delay, move || {
            let Some(guard) = weak.upgrade() else {
                return;
            };
            let Some((wait, _)) = guard.timer.take() else {
                return;
            };
            match (wait, guard.open_submenu()) {
                (Wait::Open(item), None) => {
                    if let Some(submenu) = submenu_of(&item) {
                        open_submenu(&item, &submenu);
                    }
                }
                (Wait::Leave | Wait::Rest, Some((_, submenu))) => {
                    // `popdown` would close the whole menu.
                    submenu.set_visible(false);
                    guard.pointer_moved(guard.last.get());
                }
                _ => {}
            }
        });
        *self.timer.borrow_mut() = Some((wait, timer));
    }

    fn stop_timer(&self) {
        if let Some((_, timer)) = self.timer.take() {
            timer.remove();
        }
    }

    fn open_submenu(&self) -> Option<(gtk4::Widget, gtk4::PopoverMenu)> {
        let open = self.open.borrow();
        let (item, submenu) = open.as_ref()?;
        Some((item.upgrade()?, submenu.upgrade()?))
    }

    fn items(&self) -> impl Iterator<Item = gtk4::Widget> + '_ {
        self.items.iter().filter_map(|i| i.upgrade())
    }

    fn item_at(&self, p: Point) -> Option<gtk4::Widget> {
        let menu = self.menu.upgrade()?;
        self.items().find(|item| item.is_sensitive() && holds(&menu, item, p))
    }

    /// Shows the items without a submenu to the pointer, or hides them.
    fn let_items_react(&self, react: bool) {
        for item in self.items() {
            item.set_can_target(react && submenu_of(&item).is_none());
        }
    }

    /// GTK's own highlight stays on an item with a submenu for too long, or not
    /// long enough.
    fn highlight(&self, highlighted: Option<&gtk4::Widget>) {
        for item in self.items() {
            if Some(&item) == highlighted {
                item.set_state_flags(gtk4::StateFlags::SELECTED, false);
            } else {
                item.unset_state_flags(gtk4::StateFlags::SELECTED);
            }
        }
    }
}

/// Opens the submenu of `item` for the pointer.
fn open_submenu(item: &gtk4::Widget, submenu: &gtk4::PopoverMenu) {
    // The keyboard goes on from the focused item.
    item.grab_focus();
    item.activate();
    // GTK selects the first item, as for the keyboard.
    let mut items = Vec::new();
    collect_items(submenu.upcast_ref(), &mut items);
    for item in items {
        item.unset_state_flags(gtk4::StateFlags::SELECTED);
    }
}

fn is_item(widget: &gtk4::Widget) -> bool {
    widget.type_().name() == "GtkModelButton"
}

/// The items of a menu, without those of its submenus.
fn collect_items(parent: &gtk4::Widget, items: &mut Vec<gtk4::Widget>) {
    let mut child = parent.first_child();
    while let Some(widget) = child {
        child = widget.next_sibling();
        if is_item(&widget) {
            items.push(widget);
        } else {
            collect_items(&widget, items);
        }
    }
}

fn submenu_of(item: &gtk4::Widget) -> Option<gtk4::PopoverMenu> {
    let mut child = item.first_child();
    while let Some(widget) = child {
        child = widget.next_sibling();
        if let Ok(submenu) = widget.downcast::<gtk4::PopoverMenu>() {
            return Some(submenu);
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Popovers opened by hovering a widget
// ---------------------------------------------------------------------------

/// Closes a window's hover cards, which open when the pointer rests on a
/// widget, once the pointer is neither on the widget, nor on the card, nor on
/// its way from one to the other.
///
/// This goes by the position of the pointer: GTK does not always report that it
/// left a popover.
#[derive(Clone, Default)]
pub struct HoverCards(Rc<CardState>);

#[derive(Default)]
struct CardState {
    watching: Cell<bool>,
    /// The widget the pointer rested on and the card this opened
    open: RefCell<Option<(glib::WeakRef<gtk4::Widget>, glib::WeakRef<gtk4::Popover>)>>,
    /// The pointer's way from that widget
    way: Cell<Option<Way>>,
    rest: RefCell<Option<glib::SourceId>>,
}

impl HoverCards {
    /// Opens the `card` of `widget`.
    pub fn open(&self, widget: &impl IsA<gtk4::Widget>, card: &gtk4::Popover) {
        let Some(root) = widget.root() else {
            return;
        };
        // Being on the card also counts as being on its widget.
        if card.is_visible() {
            return;
        }
        self.close();
        self.watch(&root);
        *self.0.open.borrow_mut() = Some((widget.upcast_ref().downgrade(), card.downgrade()));
        card.popup();
    }

    /// Whether the pointer is on its way to an open card. No other card should
    /// open until it is there or turns away.
    pub fn pointer_on_the_way(&self) -> bool {
        self.0.rest.borrow().is_some()
    }

    fn close(&self) {
        self.stop_rest_timer();
        self.0.way.set(None);
        if let Some(card) = self.0.open.take().and_then(|(_, card)| card.upgrade()) {
            card.popdown();
        }
    }

    fn watch(&self, root: &gtk4::Root) {
        if self.0.watching.replace(true) {
            return;
        }
        // Also sees the pointer on the card, which is a surface of its own.
        let motion = motion_everywhere();
        let state = Rc::downgrade(&self.0);
        let root_w = root.downgrade();
        let pointer_at = move |ctrl: &gtk4::EventControllerMotion, _: f64, _: f64| {
            let (Some(state), Some(root)) = (state.upgrade(), root_w.upgrade()) else {
                return;
            };
            let cards = HoverCards(state);
            match event_point(ctrl, &root) {
                Some(p) => cards.pointer_moved(&root, p),
                None => cards.stop_rest_timer(), // It arrived on the card.
            }
        };
        motion.connect_enter(pointer_at.clone());
        motion.connect_motion(pointer_at);
        let state = Rc::downgrade(&self.0);
        motion.connect_leave(move |_| {
            if let Some(cards) = state.upgrade().map(HoverCards) {
                if cards.0.open.borrow().is_some() {
                    cards.start_rest_timer();
                }
            }
        });
        root.add_controller(motion);
    }

    fn pointer_moved(&self, root: &gtk4::Root, p: Point) {
        let open = self.0.open.borrow().as_ref().map(|(w, c)| (w.upgrade(), c.upgrade()));
        let (widget, card) = match open {
            None => return,
            Some((Some(widget), Some(card))) if card.is_visible() => (widget, card),
            Some(_) => return self.close(),
        };
        if holds(root, &widget, p) {
            self.stop_rest_timer();
            self.0.way.set(Some(Way::starting_at(p)));
            return;
        }
        let mut way = self.0.way.get().or_else(|| Some(Way::starting_at(center(root, &widget)?)));
        let going_there = match (&mut way, popover_rect(&card)) {
            (Some(way), Some(target)) => way.leads_to(&target, p),
            _ => false,
        };
        self.0.way.set(way);
        if going_there {
            self.start_rest_timer();
        } else {
            self.close();
        }
    }

    fn start_rest_timer(&self) {
        self.stop_rest_timer();
        let state = Rc::downgrade(&self.0);
        let timer = glib::timeout_add_local_once(REST, move || {
            if let Some(cards) = state.upgrade().map(HoverCards) {
                cards.0.rest.take();
                cards.close();
            }
        });
        *self.0.rest.borrow_mut() = Some(timer);
    }

    fn stop_rest_timer(&self) {
        if let Some(timer) = self.0.rest.take() {
            timer.remove();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_diagonal_way_to_a_submenu_is_safe_and_other_ways_are_not() {
        // A submenu to the right of the item at (100, 50), reaching further down
        let submenu = graphene::Rect::new(200.0, 40.0, 150.0, 200.0);
        let from = (100.0, 50.0);
        for p in [(150.0, 50.0), (150.0, 100.0), (190.0, 200.0), (250.0, 100.0)] {
            assert!(on_the_way(from, &submenu, p), "{p:?} leads to the submenu");
        }
        for p in [(100.0, 80.0), (110.0, 100.0), (60.0, 50.0), (150.0, 20.0)] {
            assert!(!on_the_way(from, &submenu, p), "{p:?} leads elsewhere");
        }
        assert!(on_the_way(from, &submenu, (98.0, 52.0)), "a trembling hand");
    }

    #[test]
    fn turning_back_ends_the_way_even_inside_the_triangle() {
        let submenu = graphene::Rect::new(200.0, 40.0, 150.0, 200.0);
        let mut way = Way::starting_at((100.0, 50.0));
        for (p, going_there) in [
            ((120.0, 60.0), true),
            ((160.0, 80.0), true),
            ((158.0, 82.0), true), // trembling
            ((140.0, 75.0), false),
            ((170.0, 85.0), true),
        ] {
            assert_eq!(way.leads_to(&submenu, p), going_there, "{p:?}");
        }
    }

    #[test]
    fn the_triangle_works_for_boxes_on_every_side() {
        let from = (500.0, 500.0);
        for (x, y) in [(200.0, 450.0), (700.0, 450.0), (450.0, 200.0), (450.0, 700.0)] {
            let target = graphene::Rect::new(x, y, 100.0, 100.0);
            let middle = ((x as f64 + 50.0), (y as f64 + 50.0));
            let halfway = ((from.0 + middle.0) / 2.0, (from.1 + middle.1) / 2.0);
            let away = (2.0 * from.0 - halfway.0, 2.0 * from.1 - halfway.1);
            assert!(on_the_way(from, &target, halfway));
            assert!(!on_the_way(from, &target, away));
        }
    }
}
