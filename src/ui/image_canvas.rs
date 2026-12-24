//! The picture view for images. The picture is drawn at the size its fit mode gives, or at a zoom the user chose,
//! centred in the view and panned by an offset. Zooming and panning ease to their new place over a few frames. A
//! blurred, dimmed copy of the picture can fill the view behind it.

use std::cell::{Cell, RefCell};
use std::sync::Arc;

use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{gdk, gio, glib, graphene, gsk};

use crate::media::edit::{drag_crop, CropBox, CropHandle};
use crate::media::orientation::Orientation;
use crate::media::resample::{self, Picture, Quality};

/// How near, in pixels, a drag must start to the comparison's divider to move it.
const DIVIDER_GRAB: f64 = 16.0;
/// How near, in pixels, a pointer must be to a crop edge or corner to grab it, and how big its handles are drawn.
const CROP_GRAB: f64 = 14.0;
const CROP_HANDLE: f32 = 8.0;

/// How much one zoom step changes the scale.
const DEFAULT_ZOOM_STEP: f64 = 1.25;
/// The smallest and largest scale the zoom reaches, relative to the picture's own size.
const MIN_SCALE: f64 = 0.05;
const MAX_SCALE: f64 = 20.0;
/// How far a pan action moves the picture, in pixels.
pub const PAN_STEP: f64 = 40.0;
/// How quickly the picture eases to a new zoom or pan, as a rate per second: about 90% of the way in a quarter
/// of a second.
const EASE_RATE: f64 = 10.0;
/// The radius of the blur behind the picture, in pixels.
const BLUR_RADIUS: f64 = 40.0;
/// How dark the blurred background is: the black laid over it.
const DIM: gdk::RGBA = gdk::RGBA::new(0.0, 0.0, 0.0, 0.55);

/// A fit mode: the picture is scaled to fit the view, its width or its height, to cover the view, or shown at its own size.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Fit {
    #[default]
    Window,
    Width,
    Height,
    /// Scaled up or down until it covers the whole view, so what overhangs is cropped.
    Fill,
    Original,
}

/// How the picture is resampled when it is drawn at another size than its own. Nearest and bilinear are GTK's own
/// filters; the others are resampled, from the part of the picture in view.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Scaling {
    Nearest,
    #[default]
    Linear,
    LinearSharp,
    Cubic,
    CubicSharp,
}

impl Scaling {
    /// The behaviour a setting value names, or the default for any other.
    pub fn from_name(name: &str) -> Self {
        match name {
            "nearest" => Self::Nearest,
            "linear-sharp" => Self::LinearSharp,
            "cubic" => Self::Cubic,
            "cubic-sharp" => Self::CubicSharp,
            _ => Self::Linear,
        }
    }

    /// The resampling quality for the scalings beyond GTK's own filters.
    fn quality(self) -> Option<Quality> {
        match self {
            Self::Nearest | Self::Linear => None,
            Self::LinearSharp => Some(Quality { cubic: false, sharpen: true }),
            Self::Cubic => Some(Quality { cubic: true, sharpen: false }),
            Self::CubicSharp => Some(Quality { cubic: true, sharpen: true }),
        }
    }
}

/// What a resampled copy of the picture was made from: the picture, the part of it in view, and the size and quality
/// it was made at. A copy is drawn only while it matches what the view asks for.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Request {
    serial: u64,
    /// The part of the picture, in its own pixels: x, y, width and height.
    area: (i32, i32, i32, i32),
    /// The size the part is resampled to, in device pixels.
    size: (i32, i32),
    quality: Quality,
}

/// A part of the picture resampled for `request`.
struct Resampled {
    request: Request,
    texture: gdk::Texture,
}

/// Where the picture sits when it is shown at its own size.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum OriginalFocus {
    /// Its top edge is at the top of the view.
    Top,
    #[default]
    Center,
    /// The point under the pointer stays where it is, as when zooming at the pointer.
    Cursor,
}

impl OriginalFocus {
    /// The behaviour a setting value names, or the default for any other.
    pub fn from_name(name: &str) -> Self {
        match name {
            "top" => Self::Top,
            "cursor" => Self::Cursor,
            _ => Self::Center,
        }
    }
}

impl Fit {
    /// The name the mode is saved under.
    pub fn name(self) -> &'static str {
        match self {
            Fit::Window => "window",
            Fit::Width => "width",
            Fit::Height => "height",
            Fit::Fill => "fill",
            Fit::Original => "original",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        [Fit::Window, Fit::Width, Fit::Height, Fit::Fill, Fit::Original].into_iter().find(|fit| fit.name() == name)
    }

    /// The fit mode after this one, for cycling through them.
    pub fn next(self) -> Fit {
        match self {
            Fit::Window => Fit::Width,
            Fit::Width => Fit::Height,
            Fit::Height => Fit::Fill,
            Fit::Fill => Fit::Original,
            Fit::Original => Fit::Window,
        }
    }
}

/// How the picture is drawn: its scale, and its offset from the centre of the view.
/// How the user left a picture: its fit mode, or `None` for its zoom, and its pan.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Placement {
    fit: Option<Fit>,
    zoom: f64,
    offset: (f64, f64),
}

impl Placement {
    /// The keys a placement is saved under in a file's settings.
    const KEYS: [&'static str; 4] = ["fit", "zoom", "pan-x", "pan-y"];

    /// The settings changes that save `placement`, or that clear a saved one for `None`.
    pub fn to_settings(placement: Option<Placement>) -> Vec<(&'static str, Option<serde_yaml_ng::Value>)> {
        let Some(placement) = placement else { return Self::KEYS.iter().map(|key| (*key, None)).collect() };
        vec![
            ("fit", placement.fit.map(|fit| fit.name().into())),
            ("zoom", Some(placement.zoom.into())),
            ("pan-x", Some(placement.offset.0.into())),
            ("pan-y", Some(placement.offset.1.into())),
        ]
    }

    /// This placement with the picture centred, as it is when only the zoom is wanted.
    pub fn centered(self) -> Placement {
        Placement { offset: (0.0, 0.0), ..self }
    }

    /// The placement saved in `settings`, if there is one.
    pub fn from_settings(settings: &crate::storage::file_settings::FileSettings) -> Option<Placement> {
        let zoom = settings.get_f64("zoom")?;
        Some(Placement {
            fit: settings.get_str("fit").and_then(Fit::from_name),
            zoom,
            offset: (settings.get_f64("pan-x").unwrap_or(0.0), settings.get_f64("pan-y").unwrap_or(0.0)),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct View {
    scale: f64,
    offset: (f64, f64),
}

/// A drag moving one part of the crop selection.
#[derive(Clone, Copy)]
struct CropDrag {
    handle: CropHandle,
    start_box: CropBox,
    origin: (i32, i32),
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct ImageCanvas {
        pub(super) texture: RefCell<Option<gdk::Texture>>,
        /// The picture as the file has it, of which `texture` is the turned and mirrored copy.
        pub(super) original: RefCell<Option<gdk::Texture>>,
        pub(super) orientation: Cell<Orientation>,
        /// The fit mode, or `None` once the user has zoomed.
        pub(super) fit: Cell<Option<Fit>>,
        /// The fit mode last chosen, which a new picture gets, and whether it does rather than fitting the window.
        pub(super) last_fit: Cell<Option<Fit>>,
        pub(super) keep_fit: Cell<bool>,
        /// Where a picture shown at its own size sits.
        pub(super) original_focus: Cell<OriginalFocus>,
        /// Whether zooming out may go below the picture's own size.
        pub(super) minimum_unlocked: Cell<bool>,
        /// How much one zoom step changes the scale, as a factor.
        pub(super) zoom_step: Cell<f64>,
        /// The most fitting to the window enlarges a picture smaller than the view, as a multiple of its size; 0 has no limit.
        pub(super) expand_limit: Cell<f64>,
        /// The fit mode a picture gets when it is opened and no other is kept.
        pub(super) default_fit: Cell<Fit>,
        /// The scale used while no fit mode is set.
        pub(super) zoom: Cell<f64>,
        /// The offset the picture is panned to: where it is heading.
        pub(super) offset: Cell<(f64, f64)>,
        /// The scale last reported through `scale-changed`.
        pub(super) reported_scale: Cell<f64>,
        /// Where the pointer is over the canvas, or `None` while it is elsewhere.
        pub(super) pointer: Cell<Option<(f64, f64)>>,
        /// The offset when the current drag began, so a drag moves from there.
        pub(super) drag_start: Cell<(f64, f64)>,
        /// How the picture is drawn right now. It eases toward the target view.
        pub(super) shown: Cell<Option<View>>,
        /// The frame callback that eases `shown` toward the target, while it runs.
        pub(super) easing: RefCell<Option<gtk::TickCallbackId>>,
        /// The frame time of the last eased frame, in microseconds.
        pub(super) last_frame: Cell<i64>,
        /// Whether a blurred, dimmed, cropped copy of the picture fills the view behind it.
        pub(super) underlay: Cell<bool>,
        /// How pictures are resampled when drawn at another size than their own.
        pub(super) scaling: Cell<Scaling>,
        /// Counts the pictures shown, so a copy made for an earlier one is not drawn over a later.
        pub(super) serial: Cell<u64>,
        /// The picture's pixels, read back from the texture when a resampled copy is first wanted.
        pub(super) source: RefCell<Option<Arc<Picture>>>,
        /// The latest resampled copy, and whether one is being made.
        pub(super) resampled: RefCell<Option<Resampled>>,
        pub(super) resampling: Cell<bool>,
        /// Set once resampling fails, after which pictures are drawn with GTK's own filters.
        pub(super) resample_failed: Cell<bool>,
        /// Whether the picture is being dragged, when it is drawn as it is rather than resampled.
        pub(super) dragging: Cell<bool>,
        /// Whether enlarged pictures are drawn with linear sampling too, rather than nearest.
        pub(super) smooth_upscaling: Cell<bool>,
        /// Whether zooming and panning ease to their new place, rather than jumping there.
        pub(super) smooth_scrolling: Cell<bool>,
        /// A second picture of the same scene, as the file has it, that is drawn on the left of a divider in place of
        /// the picture, and the same turned and mirrored as the picture is.
        pub(super) compare_original: RefCell<Option<gdk::Texture>>,
        pub(super) compare: RefCell<Option<gdk::Texture>>,
        /// Where the divider is across the view, from 0 at its left edge to 1 at its right.
        pub(super) split: Cell<f64>,
        /// Whether the drag under way moves the divider rather than the picture, and where the divider was when it began.
        pub(super) dragging_split: Cell<bool>,
        pub(super) split_drag_start: Cell<f64>,
        /// The crop selection, while the picture is being cropped, in the picture's own pixels.
        pub(super) crop: RefCell<Option<CropBox>>,
        /// The width-to-height ratio the crop selection is held to, or `None` when it is free.
        pub(super) crop_aspect: Cell<Option<f64>>,
        /// The drag under way on the crop selection, if any.
        pub(super) crop_drag: Cell<Option<CropDrag>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for ImageCanvas {
        const NAME: &'static str = "RsimgvImageCanvas";
        type Type = super::ImageCanvas;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for ImageCanvas {
        fn signals() -> &'static [glib::subclass::Signal] {
            use std::sync::LazyLock;
            static SIGNALS: LazyLock<Vec<glib::subclass::Signal>> = LazyLock::new(|| {
                vec![
                    glib::subclass::Signal::builder("scale-changed").param_types([f64::static_type()]).build(),
                    glib::subclass::Signal::builder("crop-changed").build(),
                ]
            });
            SIGNALS.as_ref()
        }

        fn constructed(&self) {
            self.parent_constructed();
            self.fit.set(Some(Fit::Window));
            self.keep_fit.set(true);
            self.smooth_upscaling.set(true);
            self.smooth_scrolling.set(true);
            self.zoom_step.set(DEFAULT_ZOOM_STEP);
            // A zoomed or panned picture is drawn past the canvas, so clip it to keep it off its neighbours.
            self.obj().set_overflow(gtk::Overflow::Hidden);
            self.zoom.set(1.0);
            self.split.set(0.5);
            let obj = self.obj();
            let drag = gtk::GestureDrag::new();
            drag.connect_drag_begin({
                let weak = obj.downgrade();
                move |_, start_x, start_y| {
                    if let Some(canvas) = weak.upgrade() {
                        let imp = canvas.imp();
                        // While a crop is selected, a drag moves or reshapes it rather than panning the picture.
                        if imp.crop.borrow().is_some() {
                            let source = canvas.texture_size().map(|(w, h)| (w as i32, h as i32)).unwrap_or((1, 1));
                            let handle = match canvas.crop_hit(start_x, start_y) {
                                Some(CropHandle::Move) if imp.crop.borrow().as_ref().is_some_and(|box_| box_.is_full(source)) => {
                                    Some(CropHandle::New)
                                }
                                other => other,
                            };
                            if let Some(handle) = handle {
                                let box_ = imp.crop.borrow().as_ref().copied().unwrap_or_else(|| CropBox::full(source));
                                if handle == CropHandle::New {
                                    let origin = canvas.crop_pointer(start_x, start_y).unwrap_or((0, 0));
                                    let new_box = CropBox { x: origin.0, y: origin.1, width: 1, height: 1 };
                                    imp.crop.replace(Some(new_box));
                                    imp.crop_drag.set(Some(CropDrag { handle, start_box: new_box, origin }));
                                    canvas.emit_by_name::<()>("crop-changed", &[]);
                                } else {
                                    imp.crop_drag.set(Some(CropDrag { handle, start_box: box_, origin: (0, 0) }));
                                }
                            } else {
                                imp.crop_drag.set(None);
                            }
                            imp.dragging.set(false);
                            imp.dragging_split.set(false);
                            canvas.queue_draw();
                            return;
                        }
                        // A drag that starts on the divider moves it, and any other moves the picture as usual.
                        let divider = imp.split.get() * canvas.view_size().0;
                        if imp.compare.borrow().is_some() && (start_x - divider).abs() <= DIVIDER_GRAB {
                            imp.dragging_split.set(true);
                            imp.split_drag_start.set(divider);
                            return;
                        }
                        imp.drag_start.set(imp.offset.get());
                        imp.dragging.set(true);
                    }
                }
            });
            drag.connect_drag_update({
                let weak = obj.downgrade();
                move |_, dx, dy| {
                    if let Some(canvas) = weak.upgrade() {
                        if let Some(drag) = canvas.imp().crop_drag.get() {
                            let Some((sw, sh)) = canvas.texture_size().map(|(w, h)| (w as i32, h as i32)) else { return };
                            let (scale_x, scale_y) = canvas
                                .crop_image_rect()
                                .map(|(_, _, width, height)| (f64::from(sw) / width.max(1.0), f64::from(sh) / height.max(1.0)))
                                .unwrap_or((1.0, 1.0));
                            let updated = drag_crop(
                                drag.start_box,
                                drag.handle,
                                drag.origin,
                                dx * scale_x,
                                dy * scale_y,
                                (sw, sh),
                                canvas.imp().crop_aspect.get(),
                            );
                            canvas.imp().crop.replace(Some(updated));
                            canvas.emit_by_name::<()>("crop-changed", &[]);
                            canvas.queue_draw();
                            return;
                        }
                        if canvas.imp().dragging_split.get() {
                            let width = canvas.view_size().0.max(1.0);
                            canvas.imp().split.set(((canvas.imp().split_drag_start.get() + dx) / width).clamp(0.0, 1.0));
                            canvas.queue_draw();
                            return;
                        }
                        let (x, y) = canvas.imp().drag_start.get();
                        // A drag follows the pointer exactly, so it is not eased.
                        canvas.imp().offset.set((x + dx, y + dy));
                        canvas.snap();
                    }
                }
            });
            drag.connect_drag_end({
                let weak = obj.downgrade();
                move |_, _, _| {
                    if let Some(canvas) = weak.upgrade() {
                        canvas.imp().dragging_split.set(false);
                        canvas.imp().dragging.set(false);
                        canvas.imp().crop_drag.set(None);
                        canvas.queue_draw();
                    }
                }
            });
            obj.add_controller(drag);

            let motion = gtk::EventControllerMotion::new();
            motion.connect_motion({
                let weak = obj.downgrade();
                move |_, x, y| {
                    if let Some(canvas) = weak.upgrade() {
                        canvas.imp().pointer.set(Some((x, y)));
                        if canvas.imp().crop.borrow().is_some() {
                            canvas.set_cursor_from_name(crop_cursor(canvas.crop_hit(x, y)));
                        }
                    }
                }
            });
            motion.connect_leave({
                let weak = obj.downgrade();
                move |_| {
                    if let Some(canvas) = weak.upgrade() {
                        canvas.imp().pointer.set(None);
                        if canvas.imp().crop.borrow().is_some() {
                            canvas.set_cursor_from_name(None);
                        }
                    }
                }
            });
            obj.add_controller(motion);

        }
    }

    impl WidgetImpl for ImageCanvas {
        fn measure(&self, _orientation: gtk::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            (0, 0, -1, -1)
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let canvas = self.obj();
            let Some(texture) = self.texture.borrow().clone() else { return };
            if self.underlay.get() {
                canvas.draw_underlay(snapshot, &texture);
            }
            let Some(target) = canvas.target_view() else { return };
            // The scale the picture heads to changes with zooms, fits and the view's size; it is reported
            // after the frame, as signals should not run while drawing.
            if (self.reported_scale.get() - target.scale).abs() > f64::EPSILON {
                self.reported_scale.set(target.scale);
                let weak = canvas.downgrade();
                glib::idle_add_local_once(move || {
                    if let Some(canvas) = weak.upgrade() {
                        canvas.emit_by_name::<()>("scale-changed", &[&canvas.imp().reported_scale.get()]);
                    }
                });
            }
            // Without smooth scrolling the view is never behind the target, so nothing eases.
            let view = match self.shown.get() {
                Some(view) if self.smooth_scrolling.get() => view,
                _ => {
                    self.shown.set(Some(target));
                    target
                }
            };
            // A change in the view's size changes the target, so the picture eases to it.
            if view != target {
                canvas.ease();
            }
            let Some((x, y, width, height)) = canvas.placed(view) else { return };
            let compare = self.compare.borrow().clone();
            if let Some(compare) = compare {
                canvas.draw_compared(snapshot, &texture, &compare, (x, y, width, height), view.scale);
            } else if !canvas.draw_resampled(snapshot, view, view == target) {
                let filter = canvas.scaling_filter(view.scale);
                snapshot.append_scaled_texture(&texture, filter, &graphene::Rect::new(x as f32, y as f32, width as f32, height as f32));
            }
            if self.crop.borrow().is_some() {
                canvas.draw_crop_overlay(snapshot, (x, y, width, height));
            }
        }
    }
}

/// The cursor shown over the part of the crop selection `handle` names.
fn crop_cursor(handle: Option<CropHandle>) -> Option<&'static str> {
    match handle {
        Some(CropHandle::Move) => Some("move"),
        Some(CropHandle::Left | CropHandle::Right) => Some("ew-resize"),
        Some(CropHandle::Top | CropHandle::Bottom) => Some("ns-resize"),
        Some(CropHandle::TopLeft | CropHandle::BottomRight) => Some("nwse-resize"),
        Some(CropHandle::TopRight | CropHandle::BottomLeft) => Some("nesw-resize"),
        Some(CropHandle::New) => Some("crosshair"),
        None => None,
    }
}

/// `texture` turned and mirrored as `orientation` says.
fn oriented_texture(texture: &gdk::Texture, orientation: Orientation) -> gdk::Texture {
    if orientation.is_identity() {
        return texture.clone();
    }
    let picture = texture_picture(texture);
    let (width, height) = orientation.oriented_size(picture.width, picture.height);
    let bytes = glib::Bytes::from_owned(orientation.apply(&picture.pixels, picture.width, picture.height));
    gdk::MemoryTexture::new(width, height, gdk::MemoryFormat::R8g8b8a8Premultiplied, &bytes, width as usize * 4).upcast()
}

/// The pixels of `texture`, as premultiplied RGBA with no padding between rows.
fn texture_picture(texture: &gdk::Texture) -> Picture {
    let mut downloader = gdk::TextureDownloader::new(texture);
    downloader.set_format(gdk::MemoryFormat::R8g8b8a8Premultiplied);
    let (bytes, stride) = downloader.download_bytes();
    let (width, height) = (texture.width(), texture.height());
    let row = width as usize * 4;
    let pixels = if stride == row {
        bytes.to_vec()
    } else {
        // A short final chunk (or a stride narrower than a row) has no whole row to take; slicing it
        // at `row` would panic, so rows that are not fully there are skipped.
        bytes.chunks(stride).take(height as usize).filter_map(|line| line.get(..row)).flat_map(|line| line.iter().copied()).collect()
    };
    Picture { width, height, pixels }
}

glib::wrapper! {
    /// A picture drawn to fit or zoomed within its view, and panned by dragging or by `pan`.
    pub struct ImageCanvas(ObjectSubclass<imp::ImageCanvas>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl Default for ImageCanvas {
    fn default() -> Self {
        glib::Object::new()
    }
}

impl ImageCanvas {
    /// Shows `texture`, or nothing. The picture is centred again in the fit mode, dropping any zoom, without
    /// easing from the last one.
    pub fn set_texture(&self, texture: Option<gdk::Texture>) {
        let imp = self.imp();
        let default = imp.default_fit.get();
        let fit = if imp.keep_fit.get() { imp.last_fit.get().unwrap_or(default) } else { default };
        imp.fit.set(Some(fit));
        imp.original.replace(texture.clone());
        imp.compare_original.take();
        imp.compare.take();
        imp.orientation.set(Orientation::default());
        imp.crop.take();
        imp.crop_drag.set(None);
        imp.crop_aspect.set(None);
        imp.texture.replace(texture);
        imp.serial.set(imp.serial.get() + 1);
        imp.source.take();
        imp.resampled.take();
        imp.offset.set(self.fit_offset(fit, None));
        self.snap();
    }

    /// Turns and mirrors the picture as `orientation` says, from how the file has it. The picture is placed again in
    /// its fit mode, or centred if it is zoomed.
    pub fn set_orientation(&self, orientation: Orientation) {
        let imp = self.imp();
        let Some(original) = imp.original.borrow().clone() else { return };
        if imp.orientation.replace(orientation) == orientation {
            return;
        }
        imp.texture.replace(Some(oriented_texture(&original, orientation)));
        let compare = imp.compare_original.borrow().clone();
        imp.compare.replace(compare.map(|compare| oriented_texture(&compare, orientation)));
        imp.serial.set(imp.serial.get() + 1);
        imp.source.take();
        imp.resampled.take();
        imp.offset.set(imp.fit.get().map_or((0.0, 0.0), |fit| self.fit_offset(fit, None)));
        self.snap();
    }

    /// Shows `texture`, a picture of the same scene, on the left of a divider in place of the picture, which stays on
    /// the right. It is drawn over the same area, so the two line up whatever their sizes. `None` ends the comparison.
    /// A new picture ends it too.
    pub fn set_compare(&self, texture: Option<gdk::Texture>) {
        let imp = self.imp();
        let oriented = texture.as_ref().map(|texture| oriented_texture(texture, imp.orientation.get()));
        imp.compare_original.replace(texture);
        imp.compare.replace(oriented);
        imp.dragging_split.set(false);
        self.queue_draw();
    }

    /// The turn and mirror the picture is shown with.
    pub fn orientation(&self) -> Orientation {
        self.imp().orientation.get()
    }

    /// Starts selecting a crop of the picture, with the whole picture selected at first. The picture is
    /// fitted to the view so all of it can be seen while it is cropped.
    pub fn begin_crop(&self) -> Option<CropBox> {
        let (width, height) = self.texture_size()?;
        let source = (width as i32, height as i32);
        let crop = CropBox::full(source);
        let imp = self.imp();
        imp.crop.replace(Some(crop));
        imp.crop_aspect.set(None);
        imp.crop_drag.set(None);
        imp.fit.set(Some(Fit::Window));
        imp.last_fit.set(Some(Fit::Window));
        imp.offset.set(self.fit_offset(Fit::Window, None));
        self.snap();
        self.emit_by_name::<()>("crop-changed", &[]);
        Some(crop)
    }

    /// Stops selecting a crop of the picture, if one was being selected.
    pub fn end_crop(&self) {
        let imp = self.imp();
        if imp.crop.borrow_mut().take().is_some() {
            imp.crop_aspect.set(None);
            imp.crop_drag.set(None);
            self.set_cursor_from_name(None);
            self.queue_draw();
            self.emit_by_name::<()>("crop-changed", &[]);
        }
    }

    /// Whether the crop selection is being shown.
    pub fn is_cropping(&self) -> bool {
        self.imp().crop.borrow().is_some()
    }

    /// The crop selection, in the picture's own pixels, while it is being selected.
    pub fn crop_box(&self) -> Option<CropBox> {
        *self.imp().crop.borrow()
    }

    /// Moves the crop selection to `crop`, kept inside the picture.
    pub fn set_crop_box(&self, crop: CropBox) {
        let Some((width, height)) = self.texture_size() else { return };
        if self.imp().crop.borrow().is_none() {
            return;
        }
        self.imp().crop.replace(Some(crop.clamped((width as i32, height as i32))));
        self.queue_draw();
    }

    /// Holds the crop selection to `aspect`, its width divided by its height, or lets it be free for `None`.
    /// The selection is reshaped at once to match.
    pub fn set_crop_aspect(&self, aspect: Option<f64>) {
        let imp = self.imp();
        imp.crop_aspect.set(aspect.filter(|ratio| ratio.is_finite() && *ratio > 0.0));
        let (Some(current), Some((width, height))) = (*imp.crop.borrow(), self.texture_size()) else { return };
        let reshaped = current.with_aspect(imp.crop_aspect.get(), (width as i32, height as i32));
        imp.crop.replace(Some(reshaped));
        self.queue_draw();
        self.emit_by_name::<()>("crop-changed", &[]);
    }

    pub fn crop_aspect(&self) -> Option<f64> {
        self.imp().crop_aspect.get()
    }

    /// Calls `callback` when the crop selection changes, by a drag or a new aspect ratio.
    pub fn connect_crop_changed<F: Fn(&Self) + 'static>(&self, callback: F) -> glib::SignalHandlerId {
        self.connect_local("crop-changed", false, move |values| {
            let canvas = values[0].get::<ImageCanvas>().expect("canvas argument");
            callback(&canvas);
            None
        })
    }

    /// Fits the picture to the view in `fit` mode, placed again: centred, or as the focus says at its own size.
    pub fn set_fit(&self, fit: Fit) {
        let imp = self.imp();
        let from = self.target_view();
        imp.fit.set(Some(fit));
        imp.last_fit.set(Some(fit));
        imp.offset.set(self.fit_offset(fit, from));
        self.ease();
    }

    /// The offset a picture starts at in `fit`. At its own size that is set by the focus: at the top, or under the
    /// pointer where `from`, the view it was in, had the point that is under it. Otherwise it is centred.
    fn fit_offset(&self, fit: Fit, from: Option<View>) -> (f64, f64) {
        let imp = self.imp();
        if fit != Fit::Original {
            return (0.0, 0.0);
        }
        let offset = match (imp.original_focus.get(), from, imp.pointer.get()) {
            (OriginalFocus::Top, _, _) => (0.0, self.pan_limit(1.0).1),
            (OriginalFocus::Cursor, Some(from), Some((px, py))) => {
                let (view_width, view_height) = self.view_size();
                let (cx, cy) = (px - view_width / 2.0, py - view_height / 2.0);
                let ratio = 1.0 / from.scale;
                (cx - (cx - from.offset.0) * ratio, cy - (cy - from.offset.1) * ratio)
            }
            _ => (0.0, 0.0),
        };
        // Kept within the view's edges, so a drag starts from where the picture is.
        let (max_x, max_y) = self.pan_limit(1.0);
        (offset.0.clamp(-max_x, max_x), offset.1.clamp(-max_y, max_y))
    }

    /// Sets where a picture shown at its own size sits.
    pub fn set_original_focus(&self, focus: OriginalFocus) {
        self.imp().original_focus.set(focus);
    }

    /// Sets whether zooming out may go below the picture's own size. Locked, it stops there.
    pub fn set_minimum_unlocked(&self, unlocked: bool) {
        self.imp().minimum_unlocked.set(unlocked);
    }

    /// The scale after zooming from `scale` by `factor`. Zooming out is held at the picture's own size while the
    /// minimum is locked, though a picture already smaller than that, as a fit makes it, stays as it is.
    fn zoomed(&self, scale: f64, factor: f64) -> f64 {
        if factor >= 1.0 {
            return (scale * factor).min(MAX_SCALE);
        }
        let floor = if self.imp().minimum_unlocked.get() { MIN_SCALE } else { MIN_SCALE.max(scale.min(1.0)) };
        (scale * factor).max(floor)
    }

    /// Moves to the fit mode after the current one. From a zoom, that is the first fit mode.
    pub fn cycle_fit(&self) {
        let next = self.imp().fit.get().map_or(Fit::Window, Fit::next);
        self.set_fit(next);
    }

    /// Fits the picture again in the fit mode it was last in, or the window if it has had none.
    pub fn reset_zoom(&self) {
        self.set_fit(self.imp().last_fit.get().unwrap_or(Fit::Window));
    }

    pub fn zoom_in(&self) {
        self.zoom_by(self.imp().zoom_step.get());
    }

    pub fn zoom_out(&self) {
        self.zoom_by(1.0 / self.imp().zoom_step.get());
    }

    /// Pans the picture by `dx` and `dy` pixels, easing there, as far as it can go while still covering the view.
    pub fn pan(&self, dx: f64, dy: f64) {
        let (x, y) = self.imp().offset.get();
        self.imp().offset.set((x + dx, y + dy));
        self.ease();
    }

    /// Whether the user has zoomed the picture, rather than it being in a fit mode.
    pub fn is_zoomed(&self) -> bool {
        self.imp().fit.get().is_none()
    }

    /// The fit mode the picture is in, or `None` once the user has zoomed it.
    pub fn fit(&self) -> Option<Fit> {
        self.imp().fit.get()
    }

    /// The scale the picture is drawn at, relative to its own size.
    pub fn scale(&self) -> f64 {
        self.imp().reported_scale.get()
    }

    /// How the picture is zoomed and panned, if the user has zoomed or panned it.
    pub fn placement(&self) -> Option<Placement> {
        let imp = self.imp();
        imp.texture.borrow().as_ref()?;
        let offset = self.target_view().map_or(imp.offset.get(), |view| view.offset);
        let moved = offset.0.abs() >= 0.5 || offset.1.abs() >= 0.5;
        (imp.fit.get().is_none() || moved).then(|| Placement { fit: imp.fit.get(), zoom: imp.zoom.get(), offset })
    }

    /// How the picture is placed now, including its fit mode when it has not been panned or zoomed.
    pub fn full_placement(&self) -> Placement {
        let imp = self.imp();
        Placement { fit: imp.fit.get(), zoom: imp.zoom.get(), offset: imp.offset.get() }
    }

    /// Zooms and pans the picture as `placement` says, without easing.
    pub fn restore(&self, placement: Placement) {
        let imp = self.imp();
        imp.fit.set(placement.fit);
        imp.zoom.set(placement.zoom);
        imp.offset.set(placement.offset);
        self.snap();
    }

    /// The picture shown, at its own size and as the file has it, if there is one.
    pub fn texture(&self) -> Option<gdk::Texture> {
        self.imp().original.borrow().clone()
    }

    /// Calls `callback` with the scale the picture is drawn at, relative to its own size, when it changes.
    pub fn connect_scale_changed<F: Fn(&Self, f64) + 'static>(&self, callback: F) -> glib::SignalHandlerId {
        self.connect_local("scale-changed", false, move |values| {
            let canvas = values[0].get::<ImageCanvas>().expect("canvas argument");
            callback(&canvas, values[1].get::<f64>().expect("scale argument"));
            None
        })
    }

    /// Makes each zoom step change the scale by `percent`.
    pub fn set_zoom_step(&self, percent: i32) {
        self.imp().zoom_step.set(1.0 + f64::from(percent.max(1)) / 100.0);
    }

    /// Limits how much fitting to the window enlarges a small picture, to `factor` times its size; 0 has no limit.
    pub fn set_expand_limit(&self, factor: f64) {
        self.imp().expand_limit.set(factor);
        self.ease();
    }

    /// Sets the fit mode a new picture gets, when it is not kept from the last one.
    pub fn set_default_fit(&self, fit: Fit) {
        self.imp().default_fit.set(fit);
    }

    /// Whether zooming and panning ease to their new place over a few frames, rather than jumping there.
    pub fn set_smooth_scrolling(&self, on: bool) {
        self.imp().smooth_scrolling.set(on);
    }

    /// Sets how pictures are resampled: nearest keeps their pixels sharp. Enlarged pictures are drawn nearest too
    /// when `smooth_upscaling` is off.
    pub fn set_scaling(&self, scaling: Scaling, smooth_upscaling: bool) {
        self.imp().scaling.set(scaling);
        self.imp().smooth_upscaling.set(smooth_upscaling);
        self.queue_draw();
    }

    /// Whether a new picture keeps the fit mode last chosen, rather than fitting the window.
    pub fn set_keep_fit(&self, keep: bool) {
        self.imp().keep_fit.set(keep);
    }

    /// Draws a blurred, dimmed copy of the picture, cropped to fill the view, behind the picture. Off by default.
    pub fn set_underlay(&self, on: bool) {
        self.imp().underlay.set(on);
        self.queue_draw();
    }

    /// Zooms in a step, keeping the point under the pointer in place, or the centre if the pointer is elsewhere.
    pub fn zoom_in_at_pointer(&self) {
        self.zoom_at_pointer(self.imp().zoom_step.get());
    }

    pub fn zoom_out_at_pointer(&self) {
        self.zoom_at_pointer(1.0 / self.imp().zoom_step.get());
    }

    /// Zooms by `notches` of the scroll wheel, keeping the point of the picture under the pointer where it is, or zooming about
    /// the centre when `at_pointer` is off.
    pub fn zoom_wheel(&self, notches: f64, at_pointer: bool) {
        let factor = self.imp().zoom_step.get().powf(-notches);
        if at_pointer {
            self.zoom_at_pointer(factor);
        } else {
            self.zoom_by(factor);
        }
    }

    /// Zooms by `factor`, keeping the point of the picture under the pointer where it is.
    fn zoom_at_pointer(&self, factor: f64) {
        let Some(view) = self.target_view() else { return };
        let Some((px, py)) = self.imp().pointer.get() else {
            self.zoom_by(factor);
            return;
        };
        let scale = self.zoomed(view.scale, factor);
        let ratio = scale / view.scale;
        // The pointer's place relative to the view's centre, less the offset, is the point on the picture,
        // which moves with the scale.
        let (view_width, view_height) = self.view_size();
        let (cx, cy) = (px - view_width / 2.0, py - view_height / 2.0);
        let offset = (cx - (cx - view.offset.0) * ratio, cy - (cy - view.offset.1) * ratio);
        let imp = self.imp();
        imp.zoom.set(scale);
        imp.fit.set(None);
        imp.offset.set(offset);
        self.ease();
    }

    fn zoom_by(&self, factor: f64) {
        let Some(scale) = self.current_scale() else { return };
        self.imp().zoom.set(self.zoomed(scale, factor));
        self.imp().fit.set(None);
        self.ease();
    }

    /// Starts easing the shown view toward the target, if it is not already doing so. Without smooth scrolling
    /// the view jumps there.
    fn ease(&self) {
        if !self.imp().smooth_scrolling.get() {
            self.snap();
            return;
        }
        if self.imp().easing.borrow().is_some() {
            return;
        }
        self.imp().last_frame.set(0);
        let id = self.add_tick_callback(|canvas, clock| canvas.ease_step(clock.frame_time()));
        self.imp().easing.replace(Some(id));
    }

    /// Moves the shown view a frame closer to the target. Stops once it is there.
    fn ease_step(&self, now: i64) -> glib::ControlFlow {
        let last = self.imp().last_frame.replace(now);
        let seconds = if last == 0 { 1.0 / 60.0 } else { (now - last) as f64 / 1_000_000.0 };
        let Some(target) = self.target_view() else {
            self.imp().easing.take();
            return glib::ControlFlow::Break;
        };
        let current = self.imp().shown.get().unwrap_or(target);
        let factor = 1.0 - (-seconds * EASE_RATE).exp();
        let next = View {
            scale: current.scale + (target.scale - current.scale) * factor,
            offset: (
                current.offset.0 + (target.offset.0 - current.offset.0) * factor,
                current.offset.1 + (target.offset.1 - current.offset.1) * factor,
            ),
        };
        let settled = (next.scale - target.scale).abs() < target.scale * 1e-4
            && (next.offset.0 - target.offset.0).abs() < 0.5
            && (next.offset.1 - target.offset.1).abs() < 0.5;
        let view = if settled { target } else { next };
        self.imp().shown.set(Some(view));
        self.queue_draw();
        if settled {
            self.imp().easing.take();
            glib::ControlFlow::Break
        } else {
            glib::ControlFlow::Continue
        }
    }

    /// Jumps the shown view to the target, with no easing.
    fn snap(&self) {
        if let Some(target) = self.target_view() {
            self.imp().shown.set(Some(target));
        }
        self.queue_draw();
    }

    fn texture_size(&self) -> Option<(f64, f64)> {
        let texture = self.imp().texture.borrow().clone()?;
        let (width, height) = (f64::from(texture.width()), f64::from(texture.height()));
        (width > 0.0 && height > 0.0).then_some((width, height))
    }

    fn view_size(&self) -> (f64, f64) {
        (f64::from(self.width()), f64::from(self.height()))
    }

    /// The scale the picture is heading to, or `None` while there is no picture or the view has no size yet.
    fn current_scale(&self) -> Option<f64> {
        let (texture_width, texture_height) = self.texture_size()?;
        let (view_width, view_height) = self.view_size();
        if view_width <= 0.0 || view_height <= 0.0 {
            return None;
        }
        let fitted = |scale: f64| {
            let limit = self.imp().expand_limit.get();
            if limit > 0.0 { scale.min(limit) } else { scale }
        };
        Some(match self.imp().fit.get() {
            Some(Fit::Window) => fitted((view_width / texture_width).min(view_height / texture_height)),
            Some(Fit::Width) => view_width / texture_width,
            Some(Fit::Height) => view_height / texture_height,
            Some(Fit::Fill) => (view_width / texture_width).max(view_height / texture_height),
            Some(Fit::Original) => 1.0,
            None => self.imp().zoom.get(),
        })
    }

    /// How far a picture drawn at `scale` may be panned from the centre in each direction: half of what it overhangs
    /// the view.
    fn pan_limit(&self, scale: f64) -> (f64, f64) {
        let Some((texture_width, texture_height)) = self.texture_size() else { return (0.0, 0.0) };
        let (view_width, view_height) = self.view_size();
        let width = texture_width * scale;
        let height = texture_height * scale;
        ((width - view_width).max(0.0) / 2.0, (height - view_height).max(0.0) / 2.0)
    }

    /// The view the picture is heading to: its fit or zoom scale, and its pan, kept within the view's edges.
    fn target_view(&self) -> Option<View> {
        let scale = self.current_scale()?;
        let (max_x, max_y) = self.pan_limit(scale);
        let (x, y) = self.imp().offset.get();
        Some(View { scale, offset: (x.clamp(-max_x, max_x), y.clamp(-max_y, max_y)) })
    }

    /// Where the picture is placed in the view now, as x, y, width and height.
    fn crop_image_rect(&self) -> Option<(f64, f64, f64, f64)> {
        let view = self.target_view()?;
        self.placed(view)
    }

    /// A point of the view, in the picture's own pixels, while the picture is shown.
    fn crop_pointer(&self, x: f64, y: f64) -> Option<(i32, i32)> {
        let (ix, iy, width, height) = self.crop_image_rect()?;
        let (texture_width, texture_height) = self.texture_size()?;
        if width <= 0.0 || height <= 0.0 {
            return None;
        }
        let px = (((x - ix) / width * texture_width).floor() as i32).clamp(0, texture_width as i32 - 1);
        let py = (((y - iy) / height * texture_height).floor() as i32).clamp(0, texture_height as i32 - 1);
        Some((px, py))
    }

    /// Which part of the crop selection the pointer at `x`, `y` is over, or `New` when it is over the
    /// picture outside the selection.
    fn crop_hit(&self, x: f64, y: f64) -> Option<CropHandle> {
        let (ix, iy, width, height) = self.crop_image_rect()?;
        let (texture_width, texture_height) = self.texture_size()?;
        let crop = (*self.imp().crop.borrow())?;
        let scale_x = width / texture_width.max(1.0);
        let scale_y = height / texture_height.max(1.0);
        let left = ix + f64::from(crop.x) * scale_x;
        let top = iy + f64::from(crop.y) * scale_y;
        let right = left + f64::from(crop.width) * scale_x;
        let bottom = top + f64::from(crop.height) * scale_y;
        let near_left = (x - left).abs() <= CROP_GRAB;
        let near_right = (x - right).abs() <= CROP_GRAB;
        let near_top = (y - top).abs() <= CROP_GRAB;
        let near_bottom = (y - bottom).abs() <= CROP_GRAB;
        let within_x = x >= left - CROP_GRAB && x <= right + CROP_GRAB;
        let within_y = y >= top - CROP_GRAB && y <= bottom + CROP_GRAB;
        match (near_left, near_right, near_top, near_bottom) {
            (true, _, true, _) if within_x && within_y => return Some(CropHandle::TopLeft),
            (_, true, true, _) if within_x && within_y => return Some(CropHandle::TopRight),
            (true, _, _, true) if within_x && within_y => return Some(CropHandle::BottomLeft),
            (_, true, _, true) if within_x && within_y => return Some(CropHandle::BottomRight),
            (true, _, _, _) if within_y => return Some(CropHandle::Left),
            (_, true, _, _) if within_y => return Some(CropHandle::Right),
            (_, _, true, _) if within_x => return Some(CropHandle::Top),
            (_, _, _, true) if within_x => return Some(CropHandle::Bottom),
            _ => {}
        }
        if x >= left && x <= right && y >= top && y <= bottom {
            return Some(CropHandle::Move);
        }
        if x >= ix && x <= ix + width && y >= iy && y <= iy + height {
            return Some(CropHandle::New);
        }
        None
    }

    /// Draws the crop selection over the picture, dimming everything outside it.
    fn draw_crop_overlay(&self, snapshot: &gtk::Snapshot, area: (f64, f64, f64, f64)) {
        let Some(crop) = *self.imp().crop.borrow() else { return };
        let Some((texture_width, texture_height)) = self.texture_size() else { return };
        let (x, y, width, height) = area;
        let scale_x = width / texture_width.max(1.0);
        let scale_y = height / texture_height.max(1.0);
        let left = x + f64::from(crop.x) * scale_x;
        let top = y + f64::from(crop.y) * scale_y;
        let crop_width = f64::from(crop.width) * scale_x;
        let crop_height = f64::from(crop.height) * scale_y;
        let right = left + crop_width;
        let bottom = top + crop_height;
        let (view_width, view_height) = self.view_size();
        let shade = gdk::RGBA::new(0.0, 0.0, 0.0, 0.55);
        for (rx, ry, rw, rh) in [
            (0.0, 0.0, view_width, top),
            (0.0, bottom, view_width, view_height - bottom),
            (0.0, top, left, crop_height),
            (right, top, view_width - right, crop_height),
        ] {
            if rw > 0.0 && rh > 0.0 {
                snapshot.append_color(&shade, &graphene::Rect::new(rx as f32, ry as f32, rw as f32, rh as f32));
            }
        }
        let light = gdk::RGBA::new(1.0, 1.0, 1.0, 0.92);
        for (rx, ry, rw, rh) in [
            (left, top, crop_width, 2.0),
            (left, bottom - 2.0, crop_width, 2.0),
            (left, top, 2.0, crop_height),
            (right - 2.0, top, 2.0, crop_height),
        ] {
            if rw > 0.0 && rh > 0.0 {
                snapshot.append_color(&light, &graphene::Rect::new(rx as f32, ry as f32, rw as f32, rh as f32));
            }
        }
        let handle = f64::from(CROP_HANDLE);
        for (hx, hy) in [(left, top), (right - handle, top), (left, bottom - handle), (right - handle, bottom - handle)] {
            snapshot.append_color(&light, &graphene::Rect::new(hx as f32, hy as f32, handle as f32, handle as f32));
        }
    }

    /// Where a picture drawn as `view` is placed in the view, as x, y, width and height.
    fn placed(&self, view: View) -> Option<(f64, f64, f64, f64)> {
        let (texture_width, texture_height) = self.texture_size()?;
        let (view_width, view_height) = self.view_size();
        let width = texture_width * view.scale;
        let height = texture_height * view.scale;
        let (max_x, max_y) = self.pan_limit(view.scale);
        let x = (view_width - width) / 2.0 + view.offset.0.clamp(-max_x, max_x);
        let y = (view_height - height) / 2.0 + view.offset.1.clamp(-max_y, max_y);
        Some((x, y, width, height))
    }

    /// The filter a picture drawn at `scale` is resampled with.
    fn scaling_filter(&self, scale: f64) -> gsk::ScalingFilter {
        let enlarged = scale > 1.0;
        if self.imp().scaling.get() == Scaling::Nearest || (enlarged && !self.imp().smooth_upscaling.get()) {
            gsk::ScalingFilter::Nearest
        } else {
            gsk::ScalingFilter::Linear
        }
    }

    /// The copy of the picture that resampling makes for `view`: the part of the picture in view, at the size it is
    /// drawn in device pixels. `None` where the scaling is one of GTK's own, or nothing of the picture is in view.
    fn resample_request(&self, view: View) -> Option<Request> {
        let imp = self.imp();
        let quality = imp.scaling.get().quality()?;
        if view.scale > 1.0 && !imp.smooth_upscaling.get() {
            return None;
        }
        let (texture_width, texture_height) = self.texture_size()?;
        let (x, y, ..) = self.placed(view)?;
        let (view_width, view_height) = self.view_size();
        // What is in view, in the picture's own pixels, widened to whole pixels.
        let left = ((0.0 - x) / view.scale).floor().clamp(0.0, texture_width);
        let top = ((0.0 - y) / view.scale).floor().clamp(0.0, texture_height);
        let right = ((view_width - x) / view.scale).ceil().clamp(0.0, texture_width);
        let bottom = ((view_height - y) / view.scale).ceil().clamp(0.0, texture_height);
        let (width, height) = (right - left, bottom - top);
        if width < 1.0 || height < 1.0 {
            return None;
        }
        let device = view.scale * f64::from(self.scale_factor().max(1));
        let size = ((width * device).round().max(1.0) as i32, (height * device).round().max(1.0) as i32);
        Some(Request {
            serial: imp.serial.get(),
            area: (left as i32, top as i32, width as i32, height as i32),
            size,
            quality,
        })
    }

    /// Draws the resampled picture, where the scaling asks for it and a copy for the view is ready. Once the
    /// view has settled and no drag is under way, a copy that is not ready is started, and the picture is drawn as GTK
    /// scales it until then. Returns whether the picture was drawn.
    fn draw_resampled(&self, snapshot: &gtk::Snapshot, view: View, settled: bool) -> bool {
        let imp = self.imp();
        if imp.resample_failed.get() {
            return false;
        }
        let Some(request) = self.resample_request(view) else { return false };
        if let Some(resampled) = imp.resampled.borrow().as_ref().filter(|resampled| resampled.request == request) {
            let Some((x, y, ..)) = self.placed(view) else { return false };
            let (left, top, width, height) = request.area;
            let rect = graphene::Rect::new(
                (x + f64::from(left) * view.scale) as f32,
                (y + f64::from(top) * view.scale) as f32,
                (f64::from(width) * view.scale) as f32,
                (f64::from(height) * view.scale) as f32,
            );
            // The copy is at the size it is drawn, so it is not resampled again.
            snapshot.append_scaled_texture(&resampled.texture, gsk::ScalingFilter::Nearest, &rect);
            return true;
        }
        if settled && !imp.dragging.get() && !imp.resampling.get() {
            self.start_resample(request);
        }
        false
    }

    /// Resamples the part of the picture `request` asks for on a worker thread, then draws again with the result. If
    /// Resampling fails, the picture is drawn with GTK's own filters from then on. Reading the picture's pixels back
    /// from its texture — the first time they are wanted — happens on that worker too, not here: the download is
    /// the slow part, and doing it while drawing would hold up the frame. The download is kept for the next
    /// request, unless a new picture has been set while it ran (the serial then no longer matches).
    fn start_resample(&self, request: Request) {
        let imp = self.imp();
        enum Source {
            Downloaded(Arc<Picture>),
            Texture(gdk::Texture),
        }
        let source = match imp.source.borrow().as_ref() {
            Some(source) => Source::Downloaded(source.clone()),
            None => match imp.texture.borrow().as_ref() {
                Some(texture) => Source::Texture(texture.clone()),
                None => return,
            },
        };
        let serial = imp.serial.get();
        imp.resampling.set(true);
        let weak = self.downgrade();
        glib::spawn_future_local(async move {
            let (left, top, width, height) = request.area;
            let (out_width, out_height) = request.size;
            let made = gio::spawn_blocking(move || {
                let source = match source {
                    Source::Downloaded(source) => source,
                    Source::Texture(texture) => Arc::new(texture_picture(&texture)),
                };
                let area = resample::Rect::new(left, top, width, height);
                let made = resample::resample(&source, area, out_width, out_height, request.quality);
                (source, made)
            })
            .await;
            let Some(canvas) = weak.upgrade() else { return };
            let imp = canvas.imp();
            imp.resampling.set(false);
            match made {
                Ok((source, Ok(pixels))) => {
                    if imp.serial.get() == serial && imp.source.borrow().is_none() {
                        imp.source.replace(Some(source));
                    }
                    let bytes = glib::Bytes::from_owned(pixels);
                    let texture = gdk::MemoryTexture::new(out_width, out_height, gdk::MemoryFormat::R8g8b8a8Premultiplied, &bytes, out_width as usize * 4);
                    imp.resampled.replace(Some(Resampled { request, texture: texture.upcast() }));
                }
                Ok((source, Err(err))) => {
                    if imp.serial.get() == serial && imp.source.borrow().is_none() {
                        imp.source.replace(Some(source));
                    }
                    eprintln!("rsimgv: could not resample the picture, drawing it without: {err}");
                    imp.resample_failed.set(true);
                }
                Err(_) => {
                    eprintln!("rsimgv: resampling the picture panicked, drawing it without");
                    imp.resample_failed.set(true);
                }
            }
            canvas.queue_draw();
        });
    }

    /// Draws `compare` on the left of the divider and `texture` on the right, both over `area`, the picture's place, with
    /// the divider between them. Both are drawn with GTK's filters, so neither has more done to it than the other.
    fn draw_compared(&self, snapshot: &gtk::Snapshot, texture: &gdk::Texture, compare: &gdk::Texture, area: (f64, f64, f64, f64), scale: f64) {
        let (x, y, width, height) = area;
        let (view_width, view_height) = self.view_size();
        let divider = (self.imp().split.get() * view_width).clamp(0.0, view_width);
        let rect = graphene::Rect::new(x as f32, y as f32, width as f32, height as f32);
        let compare_scale = width / f64::from(compare.width().max(1));

        snapshot.push_clip(&graphene::Rect::new(0.0, 0.0, divider as f32, view_height as f32));
        snapshot.append_scaled_texture(compare, self.scaling_filter(compare_scale), &rect);
        snapshot.pop();
        snapshot.push_clip(&graphene::Rect::new(divider as f32, 0.0, (view_width - divider) as f32, view_height as f32));
        snapshot.append_scaled_texture(texture, self.scaling_filter(scale), &rect);
        snapshot.pop();

        // The divider: a line the height of the picture's visible part, with a grip in the middle to take hold of.
        let (top, bottom) = (y.max(0.0), (y + height).min(view_height));
        if bottom <= top {
            return;
        }
        let light = gdk::RGBA::new(1.0, 1.0, 1.0, 0.9);
        let shade = gdk::RGBA::new(0.0, 0.0, 0.0, 0.35);
        snapshot.append_color(&shade, &graphene::Rect::new(divider as f32 - 2.0, top as f32, 4.0, (bottom - top) as f32));
        snapshot.append_color(&light, &graphene::Rect::new(divider as f32 - 1.0, top as f32, 2.0, (bottom - top) as f32));
        let middle = ((top + bottom) / 2.0) as f32;
        let grip = gsk::RoundedRect::new(
            graphene::Rect::new(divider as f32 - 5.0, middle - 20.0, 10.0, 40.0),
            graphene::Size::new(5.0, 5.0),
            graphene::Size::new(5.0, 5.0),
            graphene::Size::new(5.0, 5.0),
            graphene::Size::new(5.0, 5.0),
        );
        snapshot.push_rounded_clip(&grip);
        snapshot.append_color(&light, grip.bounds());
        snapshot.pop();
    }

    /// Draws the picture cropped to cover the whole view, blurred, and dimmed, so it fills the background.
    fn draw_underlay(&self, snapshot: &gtk::Snapshot, texture: &gdk::Texture) {
        let Some((texture_width, texture_height)) = self.texture_size() else { return };
        let (view_width, view_height) = self.view_size();
        if view_width <= 0.0 || view_height <= 0.0 {
            return;
        }
        let scale = (view_width / texture_width).max(view_height / texture_height);
        let width = texture_width * scale;
        let height = texture_height * scale;
        let rect = graphene::Rect::new(
            ((view_width - width) / 2.0) as f32,
            ((view_height - height) / 2.0) as f32,
            width as f32,
            height as f32,
        );
        let whole = graphene::Rect::new(0.0, 0.0, view_width as f32, view_height as f32);
        // Clipped to the view: the cropped copy and its blur reach past it, over whatever is beside it.
        snapshot.push_clip(&whole);
        snapshot.push_blur(BLUR_RADIUS);
        snapshot.append_texture(texture, &rect);
        snapshot.pop();
        snapshot.append_color(&DIM, &whole);
        snapshot.pop();
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A canvas of 800 by 600 showing a 2000 by 1000 picture.
    fn canvas() -> ImageCanvas {
        let canvas = ImageCanvas::default();
        canvas.allocate(800, 600, -1, None);
        let bytes = glib::Bytes::from_owned(vec![0u8; 2000 * 1000 * 4]);
        canvas.set_texture(Some(gdk::MemoryTexture::new(2000, 1000, gdk::MemoryFormat::R8g8b8a8, &bytes, 2000 * 4).upcast()));
        canvas
    }

    fn scale(canvas: &ImageCanvas) -> f64 {
        canvas.target_view().expect("a view").scale
    }

    fn offset(canvas: &ImageCanvas) -> (f64, f64) {
        canvas.target_view().expect("a view").offset
    }

    pub(crate) fn run_scenarios() {
        let canvas = canvas();
        canvas.set_smooth_scrolling(false);
        assert!((scale(&canvas) - 0.4).abs() < 1e-9, "fits the window by default");

        canvas.set_fit(Fit::Fill);
        assert!((scale(&canvas) - 0.6).abs() < 1e-9, "fill covers the window, so the larger of the two scales");
        assert_eq!(Fit::Height.next(), Fit::Fill, "fill comes between height and original size");
        assert_eq!(Fit::from_name("fill"), Some(Fit::Fill));

        // With the minimum locked, zooming out stops at the picture's own size, and a fit smaller than that stays put.
        canvas.set_fit(Fit::Window);
        canvas.zoom_out();
        assert!((scale(&canvas) - 0.4).abs() < 1e-9, "a fit below 100% does not jump up when zooming out");
        canvas.zoom_in();
        assert!((scale(&canvas) - 0.5).abs() < 1e-9, "zooming in still works from a fit");
        canvas.set_fit(Fit::Original);
        canvas.zoom_in();
        canvas.zoom_out();
        canvas.zoom_out();
        assert!((scale(&canvas) - 1.0).abs() < 1e-9, "locked, zooming out stops at 100%");
        canvas.set_minimum_unlocked(true);
        canvas.zoom_out();
        assert!(scale(&canvas) < 1.0, "unlocked, zooming out goes below 100%");
        canvas.set_minimum_unlocked(false);

        // At its own size the picture sits where the focus says.
        canvas.set_original_focus(OriginalFocus::Center);
        canvas.set_fit(Fit::Original);
        assert_eq!(offset(&canvas), (0.0, 0.0), "centred");
        canvas.set_original_focus(OriginalFocus::Top);
        canvas.set_fit(Fit::Original);
        assert_eq!(offset(&canvas), (0.0, 200.0), "its top edge at the top of the view");

        // At the cursor, the point under the pointer stays under it.
        canvas.set_original_focus(OriginalFocus::Cursor);
        canvas.set_fit(Fit::Window);
        canvas.imp().pointer.set(Some((700.0, 100.0)));
        canvas.set_fit(Fit::Original);
        assert_eq!(offset(&canvas), (-450.0, 200.0), "scaled about the pointer, then held within the view's edges");
        canvas.imp().pointer.set(None);
        canvas.set_fit(Fit::Window);
        canvas.set_fit(Fit::Original);
        assert_eq!(offset(&canvas), (0.0, 0.0), "with no pointer, centred");
        resampling_scenarios();
    }

    /// Pumps the main context until `cond` holds, failing after five seconds.
    fn wait_for(what: &str, cond: impl Fn() -> bool) {
        let context = glib::MainContext::default();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !cond() {
            assert!(std::time::Instant::now() < deadline, "timed out waiting for: {what}");
            if !context.iteration(false) {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }
    }

    /// The resampled scalings are made from the part of the picture in view, at the size it is drawn.
    fn resampling_scenarios() {
        let canvas = canvas();
        canvas.set_smooth_scrolling(false);
        canvas.set_scaling(Scaling::Linear, true);
        let view = canvas.target_view().unwrap();
        assert_eq!(canvas.resample_request(view), None, "GTK's own filters need no copy");

        canvas.set_scaling(Scaling::CubicSharp, true);
        let request = canvas.resample_request(view).expect("a copy is wanted");
        assert_eq!(request.area, (0, 0, 2000, 1000), "a picture that fits is wanted whole");
        let device = canvas.scale_factor().max(1);
        assert_eq!(request.size, (800 * device, 400 * device), "at the size it is drawn, in device pixels");

        canvas.start_resample(request);
        wait_for("the copy", || canvas.imp().resampled.borrow().as_ref().is_some_and(|copy| copy.request == request));
        let copy = canvas.imp().resampled.borrow().as_ref().map(|copy| copy.texture.clone()).unwrap();
        assert_eq!((copy.width(), copy.height()), (800 * device, 400 * device));
        assert!(!canvas.imp().resample_failed.get());

        // Zoomed in, only the part in view is resampled, so the copy never outgrows the view.
        canvas.set_fit(Fit::Original);
        canvas.zoom_in();
        canvas.zoom_in();
        let zoomed = canvas.resample_request(canvas.target_view().unwrap()).unwrap();
        assert!(zoomed.size.0 <= (800 + 2) * device && zoomed.size.1 <= (600 + 2) * device, "no larger than the view: {:?}", zoomed.size);
        assert_ne!(zoomed, request, "a copy for another view is not drawn");

        // Enlarged pictures are left to GTK when smooth upscaling is off.
        canvas.set_scaling(Scaling::CubicSharp, false);
        assert_eq!(canvas.resample_request(canvas.target_view().unwrap()), None);
    }
}
