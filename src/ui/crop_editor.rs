//! A draggable rectangle over the picture for setting a video's crop. The video is shown uncropped behind it; the area
//! outside the rectangle is dimmed, and its edges and corners can be dragged. Apply or Cancel is shown over it.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk::prelude::*;
use gtk::{gdk, glib};

use crate::mpv::framing::{self, CropRect};

/// A crop as shares of the video's own width and height.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CropFraction {
    pub left: f64,
    pub top: f64,
    pub width: f64,
    pub height: f64,
}

impl CropFraction {
    pub fn full() -> Self {
        Self { left: 0.0, top: 0.0, width: 1.0, height: 1.0 }
    }

    /// `rect` of a video of `source` size, as shares.
    pub fn from_rect(rect: CropRect, source: (i32, i32)) -> Self {
        let (width, height) = (f64::from(source.0.max(1)), f64::from(source.1.max(1)));
        Self {
            left: f64::from(rect.left) / width,
            top: f64::from(rect.top) / height,
            width: f64::from(rect.width) / width,
            height: f64::from(rect.height) / height,
        }
    }

    /// The rectangle of a video of `source` size this describes, with even offsets and sizes.
    pub fn to_rect(self, source: (i32, i32)) -> CropRect {
        let (source_width, source_height) = (source.0.max(2), source.1.max(2));
        let left = (self.left.clamp(0.0, 1.0) * f64::from(source_width)).round() as i32;
        let left = (left & !1).min(source_width - 2);
        let top = (self.top.clamp(0.0, 1.0) * f64::from(source_height)).round() as i32;
        let top = (top & !1).min(source_height - 2);
        let width = ((self.width.clamp(0.0, 1.0) * f64::from(source_width)).round() as i32 & !1).max(2);
        let height = ((self.height.clamp(0.0, 1.0) * f64::from(source_height)).round() as i32 & !1).max(2);
        CropRect { width: width.min((source_width - left) & !1), height: height.min((source_height - top) & !1), left, top }
    }
}

/// The smallest share of the picture a crop edge may be dragged to.
const MIN_SHARE: f64 = 0.02;
/// How near an edge, in pixels, a drag grabs it.
const GRAB: f64 = 14.0;
const HANDLE: f32 = 8.0;

#[derive(Clone, Copy, PartialEq)]
enum Grab {
    Move,
    Left,
    Right,
    Top,
    Bottom,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

struct State {
    source: (i32, i32),
    rect: CropFraction,
    grab: Option<Grab>,
    start: (f64, f64),
    start_rect: CropFraction,
}

/// The draggable crop overlay. Keep `root` in the viewer while it is being edited.
pub struct CropEditor {
    pub root: gtk::Overlay,
}

/// The four edge values shown round the crop, as pixels of the video.
#[derive(Clone)]
struct Entries {
    left: gtk::SpinButton,
    top: gtk::SpinButton,
    right: gtk::SpinButton,
    bottom: gtk::SpinButton,
    syncing: Rc<Cell<bool>>,
}

#[derive(Clone, Copy)]
enum Edge {
    Left,
    Top,
    Right,
    Bottom,
}

impl Entries {
    fn new(source: (i32, i32), rect: CropFraction) -> Self {
        let (width, height) = (source.0.max(2), source.1.max(2));
        let left = edge_value("Left edge, in pixels", 0, width - 2);
        let top = edge_value("Top edge, in pixels", 0, height - 2);
        let right = edge_value("Right edge, in pixels", 2, width);
        let bottom = edge_value("Bottom edge, in pixels", 2, height);
        let entries = Self { left, top, right, bottom, syncing: Rc::new(Cell::new(false)) };
        sync_entries(&entries, rect, source);
        entries
    }

    fn all(&self) -> [&gtk::SpinButton; 4] {
        [&self.left, &self.top, &self.right, &self.bottom]
    }
}

/// Weak references to an `Entries`' boxes, for handlers on one of the boxes or on a sibling widget: holding
/// the `Entries` strongly there would keep every box alive through any one of them. `upgrade` rebuilds the
/// `Entries` while all four boxes are alive, as they are while the editor is shown.
#[derive(Clone)]
struct WeakEntries {
    left: glib::WeakRef<gtk::SpinButton>,
    top: glib::WeakRef<gtk::SpinButton>,
    right: glib::WeakRef<gtk::SpinButton>,
    bottom: glib::WeakRef<gtk::SpinButton>,
    syncing: Rc<Cell<bool>>,
}

impl WeakEntries {
    fn new(entries: &Entries) -> Self {
        Self {
            left: entries.left.downgrade(),
            top: entries.top.downgrade(),
            right: entries.right.downgrade(),
            bottom: entries.bottom.downgrade(),
            syncing: entries.syncing.clone(),
        }
    }

    fn upgrade(&self) -> Option<Entries> {
        Some(Entries {
            left: self.left.upgrade()?,
            top: self.top.upgrade()?,
            right: self.right.upgrade()?,
            bottom: self.bottom.upgrade()?,
            syncing: self.syncing.clone(),
        })
    }
}

fn edge_value(tooltip: &str, lower: i32, upper: i32) -> gtk::SpinButton {
    let spin = gtk::SpinButton::with_range(f64::from(lower), f64::from(upper), 2.0);
    spin.set_numeric(true);
    spin.set_digits(0);
    spin.set_width_chars(4);
    spin.set_tooltip_text(Some(tooltip));
    spin
}

fn sync_entries(entries: &Entries, rect: CropFraction, source: (i32, i32)) {
    let pixels = rect.to_rect(source);
    entries.syncing.set(true);
    entries.left.set_value(f64::from(pixels.left));
    entries.top.set_value(f64::from(pixels.top));
    entries.right.set_value(f64::from(pixels.left + pixels.width));
    entries.bottom.set_value(f64::from(pixels.top + pixels.height));
    entries.syncing.set(false);
}

/// Whether `x`, `y`, in `fixed`, is over one of the edge boxes.
fn over_entry(entries: &Entries, fixed: &gtk::Fixed, x: f64, y: f64) -> bool {
    let point = gtk::graphene::Point::new(x as f32, y as f32);
    entries.all().iter().any(|spin| spin.compute_bounds(fixed).is_some_and(|bounds| bounds.contains_point(&point)))
}

/// Puts each edge's value box at the middle of that edge of the crop, kept in view and `clear_below` pixels above the
/// bottom of the area.
fn position_entries(fixed: &gtk::Fixed, entries: &Entries, state: &State, width: i32, height: i32, clear_below: i32) {
    let picture = framing::fitted(f64::from(width), f64::from(height), f64::from(state.source.0.max(1)), f64::from(state.source.1.max(1)));
    let (left, top, crop_width, crop_height) = crop_pixels(state.rect, picture);
    let (right, bottom) = (left + crop_width, top + crop_height);
    let (box_width, box_height) = (
        f64::from(entries.left.measure(gtk::Orientation::Horizontal, -1).1),
        f64::from(entries.left.measure(gtk::Orientation::Vertical, -1).1),
    );
    let most_x = (f64::from(width) - box_width).max(0.0);
    let most_y = (f64::from(height - clear_below) - box_height).max(0.0);
    let place = |spin: &gtk::SpinButton, x: f64, y: f64| {
        fixed.move_(spin, x.clamp(0.0, most_x).round(), y.clamp(0.0, most_y).round());
    };
    place(&entries.left, left - box_width / 2.0, top + crop_height / 2.0 - box_height / 2.0);
    place(&entries.right, right - box_width / 2.0, top + crop_height / 2.0 - box_height / 2.0);
    place(&entries.top, left + crop_width / 2.0 - box_width / 2.0, top - box_height / 2.0);
    place(&entries.bottom, left + crop_width / 2.0 - box_width / 2.0, bottom - box_height / 2.0);
}

fn adjust_edge(pixels: &mut CropRect, edge: Edge, value: i32, source: (i32, i32)) {
    // Every clamp's range must be non-empty (a degenerate rect or source would invert it and panic);
    // an adjustment whose range has collapsed is skipped, leaving the edge where it was.
    match edge {
        Edge::Left => {
            let right = pixels.left + pixels.width;
            if right - 2 >= 0 {
                pixels.left = value.clamp(0, right - 2);
                pixels.width = right - pixels.left;
            }
        }
        Edge::Top => {
            let bottom = pixels.top + pixels.height;
            if bottom - 2 >= 0 {
                pixels.top = value.clamp(0, bottom - 2);
                pixels.height = bottom - pixels.top;
            }
        }
        Edge::Right => {
            if pixels.left + 2 <= source.0 {
                let right = value.clamp(pixels.left + 2, source.0);
                pixels.width = right - pixels.left;
            }
        }
        Edge::Bottom => {
            if pixels.top + 2 <= source.1 {
                let bottom = value.clamp(pixels.top + 2, source.1);
                pixels.height = bottom - pixels.top;
            }
        }
    }
}

/// Like `adjust_edge`, but the opposite edge moves to match: both are the same distance from their sides of the video.
fn adjust_edge_mirrored(pixels: &mut CropRect, edge: Edge, value: i32, source: (i32, i32)) {
    let (size, is_start) = match edge {
        Edge::Left => (source.0, true),
        Edge::Right => (source.0, false),
        Edge::Top => (source.1, true),
        Edge::Bottom => (source.1, false),
    };
    // The most each side may take, leaving the crop at least two pixels, and even so every offset stays even.
    // A source under two pixels leaves no room; the most is then zero rather than a negative bound.
    let most = (((size - 2) / 2) & !1).max(0);
    let offset = if is_start { value } else { size - value }.clamp(0, most) & !1;
    match edge {
        Edge::Left | Edge::Right => {
            pixels.left = offset;
            pixels.width = size - 2 * offset;
        }
        Edge::Top | Edge::Bottom => {
            pixels.top = offset;
            pixels.height = size - 2 * offset;
        }
    }
}

fn connect_edge(
    entry: &gtk::SpinButton,
    edge: Edge,
    state: &Rc<RefCell<State>>,
    entries: &Entries,
    area: &gtk::DrawingArea,
    shift: &Rc<Cell<bool>>,
) {
    // A press on the box's arrows carries the keys held, which the key controller does not see when focus is elsewhere.
    let press = gtk::GestureClick::new();
    press.set_propagation_phase(gtk::PropagationPhase::Capture);
    press.connect_pressed({
        let shift = shift.clone();
        move |gesture, _, _, _| shift.set(gesture.current_event_state().contains(gdk::ModifierType::SHIFT_MASK))
    });
    entry.add_controller(press);
    entry.connect_value_changed({
        let state = state.clone();
        let entries = WeakEntries::new(entries);
        let area = area.downgrade();
        let shift = shift.clone();
        move |spin| {
            let (Some(entries), Some(area)) = (entries.upgrade(), area.upgrade()) else { return };
            if entries.syncing.get() {
                return;
            }
            let (source, mut pixels) = {
                let state = state.borrow();
                (state.source, state.rect.to_rect(state.source))
            };
            let value = (spin.value().round() as i32) & !1;
            if shift.get() {
                adjust_edge_mirrored(&mut pixels, edge, value, source);
            } else {
                adjust_edge(&mut pixels, edge, value, source);
            }
            {
                let mut state = state.borrow_mut();
                state.rect = CropFraction::from_rect(pixels, source);
            }
            sync_entries(&entries, state.borrow().rect, source);
            area.queue_draw();
        }
    });
}

impl CropEditor {
    pub fn new(
        source: (i32, i32),
        rect: CropFraction,
        on_apply: impl Fn(CropFraction) + 'static,
        on_detect: impl Fn(Box<dyn FnOnce(Option<CropRect>)>) + 'static,
        on_cancel: impl Fn() + 'static,
    ) -> Self {
        let state = Rc::new(RefCell::new(State { source, rect, grab: None, start: (0.0, 0.0), start_rect: rect }));
        let area = gtk::DrawingArea::new();
        area.set_hexpand(true);
        area.set_vexpand(true);

        let entries = Entries::new(source, rect);
        let fixed = gtk::Fixed::new();
        fixed.set_hexpand(true);
        fixed.set_vexpand(true);
        for entry in entries.all() {
            fixed.put(entry, 0.0, 0.0);
        }
        // Whether Shift is held, which makes an edge's opposite follow it.
        let shift = Rc::new(Cell::new(false));
        connect_edge(&entries.left, Edge::Left, &state, &entries, &area, &shift);
        connect_edge(&entries.top, Edge::Top, &state, &entries, &area, &shift);
        connect_edge(&entries.right, Edge::Right, &state, &entries, &area, &shift);
        connect_edge(&entries.bottom, Edge::Bottom, &state, &entries, &area, &shift);
        let bar = gtk::Box::new(gtk::Orientation::Vertical, 8);

        area.set_draw_func({
            let state = state.clone();
            let entries = WeakEntries::new(&entries);
            let fixed = fixed.downgrade();
            let bar = bar.downgrade();
            move |area, cr, width, height| {
                let (Some(entries), Some(fixed), Some(bar)) = (entries.upgrade(), fixed.upgrade(), bar.upgrade()) else { return };
                let state = state.borrow();
                // The boxes stay above the action bar, which would hide any under it.
                let clear = bar.height() + bar.margin_bottom() + 4;
                position_entries(&fixed, &entries, &state, width, height, clear);
                draw(&state, area, cr, width, height);
            }
        });

        let drag = gtk::GestureDrag::new();
        drag.connect_drag_begin({
            let state = state.clone();
            let entries = WeakEntries::new(&entries);
            let area = area.downgrade();
            let fixed = fixed.downgrade();
            move |gesture, x, y| {
                let (Some(entries), Some(area), Some(fixed)) = (entries.upgrade(), area.upgrade(), fixed.upgrade()) else { return };
                // Presses on an edge box belong to it, so typing and stepping do not also drag the crop.
                if over_entry(&entries, &fixed, x, y) {
                    state.borrow_mut().grab = None;
                    gesture.set_state(gtk::EventSequenceState::Denied);
                    return;
                }
                let mut state = state.borrow_mut();
                let picture = picture_rect(&area, state.source);
                state.grab = hit(picture, state.rect, x, y);
                state.start = (x, y);
                state.start_rect = state.rect;
            }
        });
        drag.connect_drag_update({
            let state = state.clone();
            let entries = WeakEntries::new(&entries);
            let area = area.downgrade();
            let shift = shift.clone();
            move |gesture, dx, dy| {
                let (Some(entries), Some(area)) = (entries.upgrade(), area.upgrade()) else { return };
                let mirror = gesture.current_event_state().contains(gdk::ModifierType::SHIFT_MASK);
                shift.set(mirror);
                let mut state = state.borrow_mut();
                let Some(grab) = state.grab else { return };
                let picture = picture_rect(&area, state.source);
                if picture.2 <= 0.0 || picture.3 <= 0.0 {
                    return;
                }
                state.rect = drag_rect(grab, state.start_rect, dx / picture.2, dy / picture.3, mirror);
                sync_entries(&entries, state.rect, state.source);
                area.queue_draw();
            }
        });
        drag.connect_drag_end({
            let state = state.clone();
            move |_, _, _| state.borrow_mut().grab = None
        });
        // The boxes lie over the picture, so the drag is taken by their container, while presses on the boxes
        // themselves are left to them.
        fixed.add_controller(drag);

        let motion = gtk::EventControllerMotion::new();
        motion.connect_motion({
            let state = state.clone();
            let entries = WeakEntries::new(&entries);
            let area = area.downgrade();
            let fixed = fixed.downgrade();
            move |_, x, y| {
                let (Some(entries), Some(area), Some(fixed)) = (entries.upgrade(), area.upgrade(), fixed.upgrade()) else { return };
                if over_entry(&entries, &fixed, x, y) {
                    fixed.set_cursor_from_name(None);
                    return;
                }
                let state = state.borrow();
                let picture = picture_rect(&area, state.source);
                fixed.set_cursor_from_name(cursor(hit(picture, state.rect, x, y)));
            }
        });
        fixed.add_controller(motion);

        let apply = gtk::Button::with_label("Apply");
        apply.add_css_class("suggested-action");
        let cancel = gtk::Button::with_label("Cancel");
        let detect = gtk::Button::with_label("Auto-detect");
        detect.set_tooltip_text(Some("Look for the picture within the black bars of the frame shown"));
        let reset = gtk::Button::with_label("Reset");
        reset.set_tooltip_text(Some("Go back to the crop the video had when editing began"));
        let clear = gtk::Button::with_label("Clear");
        clear.set_tooltip_text(Some("Select the whole frame, so nothing is cropped"));
        bar.add_css_class("osd");
        bar.add_css_class("crop-actions");
        bar.set_halign(gtk::Align::Center);
        bar.set_valign(gtk::Align::End);
        bar.set_margin_bottom(24);
        let hint = gtk::Label::new(Some("Drag the crop or type its edges. Hold Shift to move the opposite edge to match."));
        let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        buttons.set_halign(gtk::Align::Center);
        for button in [&detect, &reset, &clear] {
            buttons.append(button);
        }
        let spacer = gtk::Separator::new(gtk::Orientation::Vertical);
        spacer.set_margin_start(4);
        spacer.set_margin_end(4);
        buttons.append(&spacer);
        buttons.append(&cancel);
        buttons.append(&apply);
        bar.append(&hint);
        bar.append(&buttons);

        let set_rect = {
            let state = state.clone();
            let entries = entries.clone();
            let area = area.clone();
            move |rect: CropFraction| {
                let source = {
                    let mut state = state.borrow_mut();
                    state.rect = rect;
                    state.source
                };
                sync_entries(&entries, rect, source);
                area.queue_draw();
            }
        };
        reset.connect_clicked({
            let set_rect = set_rect.clone();
            move |_| set_rect(rect)
        });
        clear.connect_clicked({
            let set_rect = set_rect.clone();
            move |_| set_rect(CropFraction::full())
        });
        let on_detect = Rc::new(on_detect);
        detect.connect_clicked({
            let set_rect = set_rect.clone();
            move |button| {
                // The frame takes a moment to measure, so the button waits for it.
                button.set_sensitive(false);
                button.set_label("Detecting…");
                let button = button.clone();
                let set_rect = set_rect.clone();
                (*on_detect)(Box::new(move |found| {
                    if let Some(found) = found {
                        set_rect(CropFraction::from_rect(found, source));
                    }
                    button.set_label("Auto-detect");
                    button.set_sensitive(true);
                }));
            }
        });

        let on_apply = Rc::new(on_apply);
        let on_cancel = Rc::new(on_cancel);
        apply.connect_clicked({
            let state = state.clone();
            let on_apply = on_apply.clone();
            move |_| on_apply(state.borrow().rect)
        });
        cancel.connect_clicked({
            let on_cancel = on_cancel.clone();
            move |_| on_cancel()
        });

        let root = gtk::Overlay::new();
        root.set_focusable(true);
        root.set_child(Some(&area));
        root.add_overlay(&fixed);
        root.add_overlay(&bar);
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        keys.connect_key_pressed({
            let state = state.clone();
            let entries = entries.clone();
            let on_apply = on_apply.clone();
            let on_cancel = on_cancel.clone();
            move |_, key, _, _| match key {
                gdk::Key::Escape => {
                    on_cancel();
                    glib::Propagation::Stop
                }
                gdk::Key::Return | gdk::Key::KP_Enter => {
                    // A value typed into a box is taken before the crop is applied.
                    for entry in entries.all() {
                        entry.update();
                    }
                    on_apply(state.borrow().rect);
                    glib::Propagation::Stop
                }
                _ => glib::Propagation::Proceed,
            }
        });
        keys.connect_modifiers({
            let shift = shift.clone();
            move |_, state| {
                shift.set(state.contains(gdk::ModifierType::SHIFT_MASK));
                glib::Propagation::Proceed
            }
        });
        root.add_controller(keys);
        root.grab_focus();

        Self { root }
    }
}

/// The picture's rectangle in `area`, from the video's own size.
fn picture_rect(area: &gtk::DrawingArea, source: (i32, i32)) -> (f64, f64, f64, f64) {
    framing::fitted(f64::from(area.width()), f64::from(area.height()), f64::from(source.0.max(1)), f64::from(source.1.max(1)))
}

/// The crop rectangle in `area` pixels, within `picture`.
fn crop_pixels(rect: CropFraction, picture: (f64, f64, f64, f64)) -> (f64, f64, f64, f64) {
    (
        picture.0 + rect.left.clamp(0.0, 1.0) * picture.2,
        picture.1 + rect.top.clamp(0.0, 1.0) * picture.3,
        rect.width.clamp(0.0, 1.0) * picture.2,
        rect.height.clamp(0.0, 1.0) * picture.3,
    )
}

fn hit(picture: (f64, f64, f64, f64), rect: CropFraction, x: f64, y: f64) -> Option<Grab> {
    let (left, top, width, height) = crop_pixels(rect, picture);
    let (right, bottom) = (left + width, top + height);
    let near_left = (x - left).abs() <= GRAB;
    let near_right = (x - right).abs() <= GRAB;
    let near_top = (y - top).abs() <= GRAB;
    let near_bottom = (y - bottom).abs() <= GRAB;
    let within_x = x >= left - GRAB && x <= right + GRAB;
    let within_y = y >= top - GRAB && y <= bottom + GRAB;
    match (near_left, near_right, near_top, near_bottom) {
        (true, _, true, _) if within_x && within_y => Some(Grab::TopLeft),
        (_, true, true, _) if within_x && within_y => Some(Grab::TopRight),
        (true, _, _, true) if within_x && within_y => Some(Grab::BottomLeft),
        (_, true, _, true) if within_x && within_y => Some(Grab::BottomRight),
        (true, _, _, _) if within_y => Some(Grab::Left),
        (_, true, _, _) if within_y => Some(Grab::Right),
        (_, _, true, _) if within_x => Some(Grab::Top),
        (_, _, _, true) if within_x => Some(Grab::Bottom),
        _ if x >= left && x <= right && y >= top && y <= bottom => Some(Grab::Move),
        _ => None,
    }
}

fn cursor(grab: Option<Grab>) -> Option<&'static str> {
    match grab {
        Some(Grab::Move) => Some("move"),
        Some(Grab::Left | Grab::Right) => Some("ew-resize"),
        Some(Grab::Top | Grab::Bottom) => Some("ns-resize"),
        Some(Grab::TopLeft | Grab::BottomRight) => Some("nwse-resize"),
        Some(Grab::TopRight | Grab::BottomLeft) => Some("nesw-resize"),
        None => None,
    }
}

/// `start` with the grab dragged by `dx` and `dy`, as shares of the picture. With `mirror`, the edges opposite the ones
/// dragged move to match them, staying the same distance from their sides.
fn drag_rect(grab: Grab, start: CropFraction, dx: f64, dy: f64, mirror: bool) -> CropFraction {
    let right = start.left + start.width;
    let bottom = start.top + start.height;
    let mut rect = start;
    match grab {
        Grab::Move => {
            rect.left = (start.left + dx).clamp(0.0, 1.0 - start.width);
            rect.top = (start.top + dy).clamp(0.0, 1.0 - start.height);
        }
        Grab::Left | Grab::TopLeft | Grab::BottomLeft => {
            rect.left = (start.left + dx).clamp(0.0, right - MIN_SHARE);
            rect.width = right - rect.left;
        }
        Grab::Right | Grab::TopRight | Grab::BottomRight => {
            let right = (right + dx).clamp(start.left + MIN_SHARE, 1.0);
            rect.width = right - start.left;
        }
        _ => {}
    }
    match grab {
        Grab::Top | Grab::TopLeft | Grab::TopRight => {
            rect.top = (start.top + dy).clamp(0.0, bottom - MIN_SHARE);
            rect.height = bottom - rect.top;
        }
        Grab::Bottom | Grab::BottomLeft | Grab::BottomRight => {
            let bottom = (bottom + dy).clamp(start.top + MIN_SHARE, 1.0);
            rect.height = bottom - start.top;
        }
        _ => {}
    }
    if mirror {
        rect = mirrored(grab, rect);
    }
    rect
}

/// `rect` with the edges opposite the ones `grab` holds made to match them, so each pair is equally far from the picture's
/// sides.
fn mirrored(grab: Grab, mut rect: CropFraction) -> CropFraction {
    let most = (1.0 - MIN_SHARE) / 2.0;
    match grab {
        Grab::Left | Grab::TopLeft | Grab::BottomLeft => {
            rect.left = rect.left.clamp(0.0, most);
            rect.width = 1.0 - 2.0 * rect.left;
        }
        Grab::Right | Grab::TopRight | Grab::BottomRight => {
            rect.left = (1.0 - rect.left - rect.width).clamp(0.0, most);
            rect.width = 1.0 - 2.0 * rect.left;
        }
        _ => {}
    }
    match grab {
        Grab::Top | Grab::TopLeft | Grab::TopRight => {
            rect.top = rect.top.clamp(0.0, most);
            rect.height = 1.0 - 2.0 * rect.top;
        }
        Grab::Bottom | Grab::BottomLeft | Grab::BottomRight => {
            rect.top = (1.0 - rect.top - rect.height).clamp(0.0, most);
            rect.height = 1.0 - 2.0 * rect.top;
        }
        _ => {}
    }
    rect
}

fn draw(state: &State, area: &gtk::DrawingArea, cr: &gtk::cairo::Context, width: i32, height: i32) {
    let picture = picture_rect(area, state.source);
    let (left, top, crop_width, crop_height) = crop_pixels(state.rect, picture);
    let (right, bottom) = (left + crop_width, top + crop_height);
    let (width, height) = (f64::from(width), f64::from(height));
    cr.set_source_rgba(0.0, 0.0, 0.0, 0.55);
    for (x, y, w, h) in [
        (0.0, 0.0, width, top),
        (0.0, bottom, width, height - bottom),
        (0.0, top, left, crop_height),
        (right, top, width - right, crop_height),
    ] {
        if w > 0.0 && h > 0.0 {
            cr.rectangle(x, y, w, h);
        }
    }
    let _ = cr.fill();
    cr.set_source_rgba(1.0, 1.0, 1.0, 0.92);
    for (x, y, w, h) in [
        (left, top, crop_width, 2.0),
        (left, bottom - 2.0, crop_width, 2.0),
        (left, top, 2.0, crop_height),
        (right - 2.0, top, 2.0, crop_height),
    ] {
        cr.rectangle(x, y, w, h);
    }
    for (x, y) in [(left, top), (right - f64::from(HANDLE), top), (left, bottom - f64::from(HANDLE)), (right - f64::from(HANDLE), bottom - f64::from(HANDLE))] {
        cr.rectangle(x, y, f64::from(HANDLE), f64::from(HANDLE));
    }
    let _ = cr.fill();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fraction_converts_both_ways_with_even_sizes() {
        let source = (1280, 720);
        let rect = CropRect { width: 960, height: 720, left: 160, top: 0 };
        let fraction = CropFraction::from_rect(rect, source);
        assert_eq!(fraction, CropFraction { left: 0.125, top: 0.0, width: 0.75, height: 1.0 });
        assert_eq!(fraction.to_rect(source), rect);
    }

    #[test]
    fn moving_and_resizing_stay_inside_the_picture() {
        let start = CropFraction { left: 0.25, top: 0.25, width: 0.5, height: 0.5 };
        let moved = drag_rect(Grab::Move, start, 10.0, -10.0, false);
        assert_eq!(moved, CropFraction { left: 0.5, top: 0.0, width: 0.5, height: 0.5 });
        let resized = drag_rect(Grab::Left, start, -0.1, 0.0, false);
        assert_eq!(resized, CropFraction { left: 0.15, top: 0.25, width: 0.6, height: 0.5 });
    }

    #[test]
    fn edge_values_adjust_one_side_and_stay_inside_the_video() {
        let mut pixels = CropRect { width: 400, height: 300, left: 100, top: 50 };
        adjust_edge(&mut pixels, Edge::Left, 160, (800, 600));
        assert_eq!(pixels, CropRect { width: 340, height: 300, left: 160, top: 50 });
        adjust_edge(&mut pixels, Edge::Right, 900, (800, 600));
        assert_eq!(pixels.left + pixels.width, 800, "the right edge stops at the video");
        adjust_edge(&mut pixels, Edge::Top, 0, (800, 600));
        assert_eq!(pixels.top, 0);
        adjust_edge(&mut pixels, Edge::Bottom, 100, (800, 600));
        assert_eq!(pixels.height, 100, "the bottom cannot pass the top");
    }

    #[test]
    fn a_dragged_edge_can_take_its_opposite_with_it() {
        let start = CropFraction { left: 0.1, top: 0.0, width: 0.7, height: 1.0 };
        let left = drag_rect(Grab::Left, start, 0.1, 0.0, true);
        assert!((left.left - 0.2).abs() < 1e-9 && (left.width - 0.6).abs() < 1e-9, "the right edge follows the left");
        let right = drag_rect(Grab::Right, start, 0.1, 0.0, true);
        assert!(right.left.abs() < 1e-9 && (right.width - 1.0).abs() < 1e-9, "the right edge stops at the picture, and the left matches it");
        let corner = drag_rect(Grab::TopLeft, start, 0.05, 0.1, true);
        assert!((corner.left - 0.15).abs() < 1e-9 && (corner.top - 0.1).abs() < 1e-9 && (corner.height - 0.8).abs() < 1e-9);
    }

    #[test]
    fn typed_edges_can_take_their_opposite_with_them() {
        let source = (800, 600);
        let mut pixels = CropRect { width: 800, height: 600, left: 0, top: 0 };
        adjust_edge_mirrored(&mut pixels, Edge::Left, 100, source);
        assert_eq!(pixels, CropRect { width: 600, height: 600, left: 100, top: 0 });
        adjust_edge_mirrored(&mut pixels, Edge::Bottom, 500, source);
        assert_eq!(pixels, CropRect { width: 600, height: 400, left: 100, top: 100 });
        adjust_edge_mirrored(&mut pixels, Edge::Right, 0, source);
        assert!(pixels.width >= 2 && pixels.left == 398, "an edge cannot pass the middle");
    }
}
