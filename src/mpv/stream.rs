//! A GTK media stream played by libmpv, so a `GtkPicture` and the viewer's controls can use it like a
//! `GtkMediaFile`. libmpv decodes each frame and renders it in software into memory on a render thread, and the frame becomes a
//! texture here.
//!
//! One player serves every stream of a window: it is made for the first video, and each later video is loaded
//! into it. The stream made last is the current one; the player's events and frames go to it, and older streams
//! let go of the player. A new player is made only when the mpv options change. Each window has slots of its
//! own (see `WindowKey`), so two windows play independently; a stream made without an owner (the legacy
//! constructors) shares the fallback slot, as streams did before windows were keyed.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::Path;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use gtk::glib::subclass::Signal;
use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{gdk, gio, glib};

use super::framing::{self, Backdrop, CropMethod, CropRect, Framing};
use super::render::FrameImage;
use super::{config_generation, gl, Event, Player, RenderedFrame};
use crate::media::chapters::Chapter;
use crate::media::orientation::Orientation;
use crate::media::zoom::Zoom;

/// The ids observed properties are reported under.
const DURATION: u64 = 1;
const TIME_POS: u64 = 2;
const EOF_REACHED: u64 = 3;
const SPEED: u64 = 4;
const ESTIMATED_FPS: u64 = 5;

/// The widest a frame is rendered, in pixels; wider sizes are scaled down to keep software rendering quick.
const MAX_FRAME_WIDTH: i32 = 2560;
/// The widest a video can be and still be rendered at its own size, however much bigger it is shown: it is rendered by the CPU,
/// which scales every pixel it is asked for, and GTK scales the frame up on the GPU for little cost. What mpv draws in the frame,
/// such as subtitles and its OSD, is scaled up with it, so it is softer than if it were drawn at the size shown. Wider videos
/// are rendered at the size shown, so that text stays sharp.
const OWN_SIZE_MAX_WIDTH: i32 = 1280;

const MICROS: f64 = 1_000_000.0;

/// What a frame was before the framing changed, so it can be drawn where the new framing will put it while the player
/// makes a new frame.
#[derive(Clone, Copy)]
pub(super) struct Transition {
    kind: TransitionKind,
    /// The video's own size before the change.
    source: (i32, i32),
    /// The crop the old frame was, or the crop the new frame will be.
    crop: CropRect,
}

#[derive(Clone, Copy)]
enum TransitionKind {
    /// The old frame is cropped, and is drawn inside the crop in the full picture.
    Uncrop,
    /// The old frame is the full picture, and is drawn cropped to the new crop.
    Crop,
}

/// How often the video is looked at for where to crop it, at first, and the longest wait between looks once what is found has
/// stopped changing. The wait doubles for each look that finds the crop as it was.
const CROP_INTERVAL: std::time::Duration = std::time::Duration::from_secs(1);
const CROP_INTERVAL_MAX: std::time::Duration = std::time::Duration::from_secs(8);

/// How far apart, in seconds, the two frames are that the area that moves is found from.
const MOTION_GAP: f64 = 0.1;

/// How much smaller than the bare strip it fills the backdrop is made, in pixels: it is blurred at that size, which costs
/// little, and the display scales it up as it draws it.
const BACKDROP_SHRINK: f64 = 8.0;

/// How long the window's size must stay as it is before the video is rendered again at the size shown. A size that changes more
/// often than this, such as while the window is dragged, is followed once it settles, with the frame rendered before scaled
/// to fit meanwhile.
const RESIZE_SETTLE: std::time::Duration = std::time::Duration::from_millis(120);

/// How long a full-frame capture may wait for the player before it gives up and puts the display filters back,
/// whether or not its frame ever came back.
const FULL_SCREENSHOT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// How often the position is reported to GTK, and so to the controls, while the video plays.
const POSITION_INTERVAL: std::time::Duration = std::time::Duration::from_millis(100);

/// How long the backdrop is left as it is while the video plays, before it is made again from the frame. It is a blur, so it
/// need not keep up with every frame.
const BACKDROP_INTERVAL: std::time::Duration = std::time::Duration::from_millis(150);

/// The wait before the next look for the crop, after `settled` looks in a row that found it as it was.
fn crop_delay(settled: u32) -> std::time::Duration {
    (CROP_INTERVAL * 2u32.saturating_pow(settled.min(4))).min(CROP_INTERVAL_MAX)
}

/// The backdrop for an area of the size `area`, from a `frame` with its size: for each bare strip of the area round the picture,
/// the part of the frame that, covering the area, lies under it, shrunk to an eighth, blurred and dimmed, with its size. They are
/// drawn as they are, so only the small pixels are ever blurred. This takes too long for the main thread while a video plays.
fn make_backdrop(frame: &(glib::Bytes, i32, i32), area: (f64, f64), scale: f64, backdrop: Backdrop, scratch: &mut Vec<u8>) -> Vec<(Vec<u8>, usize, usize)> {
    let (pixels, width, height) = frame;
    let (width, height) = (*width, *height);
    let (area_width, area_height) = area;
    let fitted = framing::fitted(area_width, area_height, f64::from(width), f64::from(height));
    let (cover_x, cover_y, cover_width, _) = framing::covering(area_width, area_height, f64::from(width), f64::from(height), backdrop.zoom);
    // Area units per pixel of the frame, when it covers the area.
    let per_pixel = cover_width / f64::from(width);
    let radius = (f64::from(backdrop.blur.max(1)) * 4.0 * scale / BACKDROP_SHRINK).round().max(1.0) as usize;
    let mut pieces = Vec::new();
    for (x, y, strip_width, strip_height) in framing::bars(area_width, area_height, fitted) {
        let out_width = ((strip_width * scale / BACKDROP_SHRINK).ceil() as usize).max(1);
        let out_height = ((strip_height * scale / BACKDROP_SHRINK).ceil() as usize).max(1);
        let region = ((x - cover_x) / per_pixel, (y - cover_y) / per_pixel, (x + strip_width - cover_x) / per_pixel, (y + strip_height - cover_y) / per_pixel);
        let mut small = framing::shrink_region(pixels, width as usize, height as usize, region, out_width, out_height);
        framing::blur_and_dim(&mut small, scratch, out_width, out_height, radius, backdrop.dim);
        pieces.push((small, out_width, out_height));
    }
    pieces
}

/// One greyscale frame of the video at `path`, `seconds` in, scaled by ffmpeg to the size `width` by `height`.
fn grab_gray(path: &Path, seconds: f64, width: i32, height: i32) -> Option<Vec<u8>> {
    let frame = crate::fs::thumbnail::run_program(
        std::process::Command::new("ffmpeg")
            .args(["-v", "error", "-ss", &format!("{seconds:.3}"), "-i"])
            .arg(path)
            .args(["-frames:v", "1", "-vf", &format!("scale={width}:{height}:flags=area"), "-f", "rawvideo", "-pix_fmt", "gray", "-"]),
    )
    .ok()
    .flatten()?;
    (frame.len() == (width.max(0) * height.max(0)) as usize).then_some(frame)
}

/// How many frames edge detection across frames looks at, and how far apart they are, in seconds.
const ACROSS_FRAMES: usize = 4;
const ACROSS_GAP: f64 = 2.0;

/// Draws the old frame where the new framing will put it, until the player renders a frame with that framing.
fn draw_transition(snapshot: &gtk::Snapshot, width: f64, height: f64, frame: &gdk::Texture, transition: Transition) {
    let whole = gtk::graphene::Rect::new(0.0, 0.0, width as f32, height as f32);
    snapshot.append_color(&gdk::RGBA::BLACK, &whole);
    let (source_width, source_height) = (f64::from(transition.source.0.max(1)), f64::from(transition.source.1.max(1)));
    let (crop_width, crop_height) = (f64::from(transition.crop.width.max(0)), f64::from(transition.crop.height.max(0)));
    if crop_width <= 0.0 || crop_height <= 0.0 {
        return;
    }
    match transition.kind {
        TransitionKind::Uncrop => {
            let (x, y, width, height) = framing::fitted(width, height, source_width, source_height);
            let (crop_x, crop_y) = (x + width * f64::from(transition.crop.left) / source_width, y + height * f64::from(transition.crop.top) / source_height);
            let (crop_width, crop_height) = (width * crop_width / source_width, height * crop_height / source_height);
            snapshot.append_texture(frame, &gtk::graphene::Rect::new(crop_x as f32, crop_y as f32, crop_width as f32, crop_height as f32));
        }
        TransitionKind::Crop => {
            let (crop_x, crop_y, crop_width, crop_height) = framing::fitted(width, height, crop_width, crop_height);
            let full_width = crop_width * source_width / f64::from(transition.crop.width.max(1));
            let full_height = crop_height * source_height / f64::from(transition.crop.height.max(1));
            let x = crop_x - full_width * f64::from(transition.crop.left) / source_width;
            let y = crop_y - full_height * f64::from(transition.crop.top) / source_height;
            snapshot.push_clip(&whole);
            snapshot.append_texture(frame, &gtk::graphene::Rect::new(x as f32, y as f32, full_width as f32, full_height as f32));
            snapshot.pop();
        }
    }
}

/// Where to crop the video at `path`, which is `width` by `height`, at `position` seconds, found by `method` from frames decoded
/// from the file. The frames are scaled down by ffmpeg, and the rectangle found in them is scaled back up. This reads the file,
/// so it runs on a worker thread.
fn measure_frames(method: CropMethod, path: &Path, position: f64, width: i32, height: i32) -> Option<CropRect> {
    let (small_width, small_height) = framing::measure_size(width, height);
    let soft_max = framing::soft_pixels(small_width, width);
    if matches!(method, CropMethod::Edges | CropMethod::Across) {
        let frames: Vec<Vec<u8>> = (0..ACROSS_FRAMES)
            .filter_map(|index| grab_gray(path, position + index as f64 * ACROSS_GAP, small_width, small_height))
            .collect();
        let found = if method == CropMethod::Across {
            framing::find_picture_across(&frames, small_width as usize, small_height as usize, framing::EDGE_THRESHOLD, soft_max)
        } else {
            frames.first().and_then(|first| {
                framing::measure(method, first, None, small_width as usize, small_height as usize, soft_max)
            })
        }?;
        let found = framing::trim_solid_edges(found, &frames, small_width as usize, small_height as usize);
        return Some(framing::scaled_up(found, (small_width, small_height), (width, height)));
    }
    let first = grab_gray(path, position, small_width, small_height)?;
    let later = (method == CropMethod::Static).then(|| grab_gray(path, position + MOTION_GAP, small_width, small_height)).flatten();
    let found = framing::measure(method, &first, later.as_deref(), small_width as usize, small_height as usize, soft_max)?;
    Some(framing::scaled_up(found, (small_width, small_height), (width, height)))
}

/// `width` by `height`, scaled down to the widest frame rendered, keeping the aspect ratio.
fn capped(width: i32, height: i32) -> (i32, i32) {
    if width > MAX_FRAME_WIDTH {
        let height = (f64::from(height) * f64::from(MAX_FRAME_WIDTH) / f64::from(width)).round() as i32;
        return (MAX_FRAME_WIDTH, height);
    }
    (width, height)
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct MpvStream {
        /// The shared player, while this is the current stream.
        pub(super) player: RefCell<Option<Rc<Player>>>,
        /// Which shared player this stream plays through: the viewer's, or the browse view's previews'.
        pub(super) slot: Cell<super::Slot>,
        /// The window whose slot this stream plays through, learned at construction; the fallback key (0) when
        /// the stream was made without an owner.
        pub(super) key: Cell<super::WindowKey>,
        /// The turn and mirror the user gave the video. The player is shared, so each load sets it again.
        pub(super) orientation: Cell<Orientation>,
        /// How far the video is zoomed in, and where. The player is shared, so each load sets it again.
        pub(super) zoom: Cell<Zoom>,
        /// Whether the player has loaded this stream's file, so events from the file before it are ignored.
        pub(super) loaded: Cell<bool>,
        /// The volume the player is given, as a fraction of full, when it is above what the stream's own volume allows.
        pub(super) level: Cell<Option<f64>>,
        /// The latest frame, and the video's size, which the frame's intrinsic size is.
        pub(super) frame: RefCell<Option<gdk::Texture>>,
        /// A frame to keep drawing at a crop's place while the player changes its framing.
        pub(super) transition: RefCell<Option<Transition>>,
        pub(super) frame_size: Cell<(i32, i32)>,
        /// The size frames are rendered at, in device pixels: the size shown, so mpv's OSD is drawn sharp.
        pub(super) render_size: Cell<(i32, i32)>,
        /// Whether frames are of the whole area, with the backdrop drawn into them by libmpv, instead of the picture alone.
        pub(super) frame_fills: Cell<bool>,
        /// The display's scale, which may be fractional, and turns the size shown into device pixels.
        pub(super) scale: Cell<f64>,
        /// The latest frame with its size, which the backdrop is made from.
        pub(super) last_frame: RefCell<Option<(glib::Bytes, i32, i32)>>,
        /// The size to render at once the window's size settles, when it was last rendered at a new size, and the timer that waits
        /// for it to settle.
        pub(super) wanted_size: Cell<(i32, i32)>,
        pub(super) resized_at: Cell<Option<std::time::Instant>>,
        pub(super) resize_timer: RefCell<Option<glib::SourceId>>,
        /// The size of the area the stream was last drawn into, and the blurred pieces of the backdrop for the bare strips of
        /// it, in order. While the next are made, the ones before are stretched to fit the strips as they are now.
        pub(super) area: Cell<(f64, f64)>,
        pub(super) backdrop: RefCell<Vec<gdk::Texture>>,
        /// When the backdrop was last made, and whether it must be made again from the next frame whatever the time, such as
        /// after a seek. The scratch space is the blur's, kept between backdrops.
        pub(super) backdrop_at: Cell<Option<std::time::Instant>>,
        pub(super) backdrop_stale: Cell<bool>,
        pub(super) blur_scratch: RefCell<Vec<u8>>,
        /// Whether a worker thread is making the backdrop, and whether it must be made again once that is done, as the frame,
        /// the area or the framing changed meanwhile.
        pub(super) backdrop_busy: Cell<bool>,
        pub(super) backdrop_again: Cell<bool>,
        pub(super) duration: Cell<i64>,
        /// The video's chapters, read once its file has loaded, and a count of how many times they were read.
        pub(super) chapters: RefCell<Vec<Chapter>>,
        pub(super) chapters_read: Cell<u64>,
        /// The speed and frame rate mpv last reported, so they are read without asking the mpv core, which can be busy. The
        /// frame rate is the container's, or the one measured while playing when it declares none.
        pub(super) speed: Cell<Option<f64>>,
        pub(super) container_fps: Cell<Option<f64>>,
        pub(super) estimated_fps: Cell<Option<f64>>,
        /// Whether a seek is under way, to report when it lands.
        pub(super) seeking: Cell<bool>,
        /// The latest position mpv gave, in microseconds; when GTK was last given one; and the timer that gives it the latest
        /// once the interval is up, if some were held back.
        pub(super) position: Cell<i64>,
        pub(super) position_at: Cell<Option<std::time::Instant>>,
        pub(super) position_timer: RefCell<Option<glib::SourceId>>,
        /// The file this plays, how its frame is to be framed, and the crop in use. The timer looks for where to crop, and the
        /// candidate is the last measurement made from frames, which the next must agree with to be used.
        pub(super) path: RefCell<std::path::PathBuf>,
        pub(super) framing: Cell<Framing>,
        /// The output aspect ratio override, or `None` for the video's own.
        pub(super) aspect: Cell<Option<(i32, i32)>>,
        pub(super) crop: Cell<Option<CropRect>>,
        pub(super) crop_candidate: Cell<Option<CropRect>>,
        /// Whether the crop in use is held, so it is not looked for again.
        pub(super) crop_locked: Cell<bool>,
        pub(super) crop_timer: RefCell<Option<glib::SourceId>>,
        pub(super) crop_busy: Cell<bool>,
        /// How many looks in a row found the crop as it was, which lengthens the wait for the next, and the position the last
        /// look was at, so a paused video is not looked at again until it moves.
        pub(super) crop_settled: Cell<u32>,
        pub(super) crop_looked_at: Cell<Option<i64>>,
        /// Whether a full-frame capture has taken rsimgv's display filters out of the player's chain. While it
        /// lasts, changes to the framing, turn, zoom and interpolation are kept here and put in the chain again
        /// when the capture ends, and frames rendered with the full frame are not shown.
        pub(super) full_screenshot: Cell<bool>,
        /// Whether a full-frame capture is waiting for the frame decoded with the filters out to be shown, so
        /// its capture is only asked for when that frame restarts playback.
        pub(super) full_screenshot_awaiting: Cell<bool>,
        /// Callbacks waiting for a full-frame capture, in the order they were asked for. The first is the one
        /// in flight, when there is one.
        pub(super) full_screenshot_waiting: RefCell<Vec<Box<dyn FnOnce(Option<gdk::Texture>)>>>,
        /// The full-frame capture in flight, counted up at each one: a reply that comes in after its capture
        /// timed out finds a different count and is let go.
        pub(super) full_screenshot_generation: Cell<u64>,
        /// The timer that ends a full-frame capture the player never answers.
        pub(super) full_screenshot_timer: RefCell<Option<glib::SourceId>>,
        /// An interpolation filter set while the display filters are suspended, to put in place of the one
        /// remembered when they are restored.
        pub(super) full_screenshot_interpolation: RefCell<Option<(String, Option<String>)>>,
        /// Callbacks waiting for async screenshots, in the order they were asked for.
        pub(super) screenshot_pending: RefCell<Vec<Box<dyn FnOnce(Option<gdk::Texture>)>>>,
        /// Captures asked for while a seek is still landing, issued once it has: a capture asked for in
        /// that window can leave the core waiting on a frame the seek has yet to produce.
        pub(super) screenshot_held: RefCell<Vec<Box<dyn FnOnce(Option<gdk::Texture>)>>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for MpvStream {
        const NAME: &'static str = "RsimgvMpvStream";
        type Type = super::MpvStream;
        type ParentType = gtk::MediaStream;
        type Interfaces = (gdk::Paintable,);
    }

    impl ObjectImpl for MpvStream {
        fn signals() -> &'static [Signal] {
            use std::sync::LazyLock;
            static SIGNALS: LazyLock<Vec<Signal>> = LazyLock::new(|| vec![Signal::builder("seek-requested").build(), Signal::builder("first-frame").build()]);
            SIGNALS.as_ref()
        }

        fn constructed(&self) {
            self.parent_constructed();
            // Looping is done by libmpv, so the end is never reached while it is on.
            self.obj().connect_loop_notify(|stream| {
                if let Some(player) = stream.imp().player.borrow().as_ref() {
                    player.set_string("loop-file", if stream.is_loop() { "inf" } else { "no" });
                }
            });
        }

        fn dispose(&self) {
            self.obj().stop();
        }
    }

    impl MediaStreamImpl for MpvStream {
        fn play(&self) -> bool {
            let obj = self.obj();
            if let Some(player) = self.player.borrow().as_ref() {
                if obj.is_ended() {
                    let _ = player.command(&["seek", "0", "absolute"]);
                }
                player.set_flag("pause", false);
            }
            true
        }

        fn pause(&self) {
            if let Some(player) = self.player.borrow().as_ref() {
                player.set_flag("pause", true);
            }
            self.obj().report_position(true);
        }

        fn seek(&self, timestamp: i64) {
            // Sent before the seek, so a filter taken out in response is out of the way when it lands.
            self.obj().emit_by_name::<()>("seek-requested", &[]);
            self.backdrop_stale.set(true);
            // Where it lands may have other bars.
            self.crop_settled.set(0);
            let seconds = format!("{:.6}", timestamp as f64 / MICROS);
            let result = self.player.borrow().as_ref().map(|player| player.command(&["seek", &seconds, "absolute"]));
            if matches!(result, Some(Ok(()))) {
                self.seeking.set(true);
            } else {
                self.obj().seek_failed();
            }
        }

        fn update_audio(&self, muted: bool, volume: f64) {
            if let Some(player) = self.player.borrow().as_ref() {
                player.set_flag("mute", muted);
                player.set_double("volume", self.level.get().unwrap_or(volume) * 100.0);
            }
        }
    }

    impl PaintableImpl for MpvStream {
        fn snapshot(&self, snapshot: &gdk::Snapshot, width: f64, height: f64) {
            let stream = self.obj();
            stream.fit_render(width, height);
            let snapshot = snapshot.downcast_ref::<gtk::Snapshot>().expect("a GTK snapshot");
            if let Some(transition) = *self.transition.borrow() {
                let Some(frame) = self.frame.borrow().clone() else { return };
                draw_transition(snapshot, width, height, &frame, transition);
                return;
            }
            let Some(frame) = self.frame.borrow().clone() else { return };
            // The frame is the picture alone, as big as fits. The blurred, dimmed pieces of it, if there is a backdrop, fill the
            // bare strips round it, and otherwise they are black.
            if self.framing.get().backdrop.is_none() {
                snapshot.append_color(&gdk::RGBA::BLACK, &gtk::graphene::Rect::new(0.0, 0.0, width as f32, height as f32));
            }
            let (frame_width, frame_height) = (f64::from(frame.width()), f64::from(frame.height()));
            if self.frame_fills.get() {
                // The frame has the backdrop drawn into it. While one at the new size is on its way after a resize, stretched it
                // only fills the edges, which are a blur, and the picture in it is laid over that at its right shape and place.
                let whole = gtk::graphene::Rect::new(0.0, 0.0, width as f32, height as f32);
                snapshot.append_texture(&frame, &whole);
                let (video_width, video_height) = self.frame_size.get();
                if let Some((x, y, shown_width, shown_height)) = framing::resized_frame((width, height), (frame_width, frame_height), (f64::from(video_width), f64::from(video_height))) {
                    snapshot.push_clip(&whole);
                    snapshot.append_texture(&frame, &gtk::graphene::Rect::new(x as f32, y as f32, shown_width as f32, shown_height as f32));
                    snapshot.pop();
                }
                return;
            }
            let (x, y, shown_width, shown_height) = framing::fitted(width, height, frame_width, frame_height);
            let strips = framing::bars(width, height, (x, y, shown_width, shown_height));
            for (piece, (strip_x, strip_y, strip_width, strip_height)) in self.backdrop.borrow().iter().zip(strips) {
                let strip = gtk::graphene::Rect::new(strip_x as f32, strip_y as f32, strip_width as f32, strip_height as f32);
                snapshot.append_scaled_texture(piece, gtk::gsk::ScalingFilter::Linear, &strip);
            }
            snapshot.append_texture(&frame, &gtk::graphene::Rect::new(x as f32, y as f32, shown_width as f32, shown_height as f32));
        }

        fn intrinsic_width(&self) -> i32 {
            self.frame_size.get().0
        }

        fn intrinsic_height(&self) -> i32 {
            self.frame_size.get().1
        }

        fn intrinsic_aspect_ratio(&self) -> f64 {
            let (width, height) = self.frame_size.get();
            if width > 0 && height > 0 { f64::from(width) / f64::from(height) } else { 0.0 }
        }
    }
}

glib::wrapper! {
    pub struct MpvStream(ObjectSubclass<imp::MpvStream>)
        @extends gtk::MediaStream,
        @implements gdk::Paintable;
}

/// Which window a slot belongs to, by the owning window object's identity (its `GObject` address). The default
/// key, 0, is the fallback slot for streams made without an owner (the legacy constructors, and previews until
/// their call sites pass an owner); it is never pruned, and holds at most one player of each kind, as the single
/// global slots did for one window.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq, Hash)]
pub(crate) struct WindowKey(usize);

impl WindowKey {
    fn of(owner: &glib::Object) -> Self {
        Self(<glib::Object as glib::object::ObjectType>::as_ptr(owner) as usize)
    }
}

/// A shared player, with the mpv options, whether it renders with OpenGL and the config generation it was made with.
type SharedPlayer = (String, bool, u64, Rc<Player>);

/// One kind's slot within a window: its shared player, and the stream that player is playing for.
#[derive(Default)]
struct SlotEntry {
    shared: Option<SharedPlayer>,
    current: glib::WeakRef<MpvStream>,
}

/// Everything one window's streams play through: the viewer's slot and the browse view's preview slot (kept apart
/// so a preview never takes the viewer's video away), and a weak reference to the owning window, kept so the entry
/// can be pruned once the window is gone. The fallback key's owner is empty and its entry is never pruned.
struct SlotState {
    owner: glib::WeakRef<glib::Object>,
    viewer: SlotEntry,
    preview: SlotEntry,
}

impl SlotState {
    fn new(owner: Option<&glib::Object>) -> Self {
        Self {
            owner: owner.map_or_else(glib::WeakRef::new, |owner| owner.downgrade()),
            viewer: SlotEntry::default(),
            preview: SlotEntry::default(),
        }
    }

    fn entry(&mut self, slot: Slot) -> &mut SlotEntry {
        match slot {
            Slot::Viewer => &mut self.viewer,
            Slot::Preview => &mut self.preview,
        }
    }

    fn entry_ref(&self, slot: Slot) -> &SlotEntry {
        match slot {
            Slot::Viewer => &self.viewer,
            Slot::Preview => &self.preview,
        }
    }
}

/// The players of a removed slot state, taken so they can be dropped after the slot map's borrow is released.
fn slot_players(state: SlotState) -> Vec<Rc<Player>> {
    let SlotState { viewer, preview, .. } = state;
    [viewer, preview].into_iter().filter_map(|entry| entry.shared).map(|(_, _, _, player)| player).collect()
}

/// The state for `key`, made (recording `owner`, if given) when there is none yet.
fn slot_state_mut<'a>(slots: &'a mut HashMap<WindowKey, SlotState>, key: WindowKey, owner: Option<&glib::Object>) -> &'a mut SlotState {
    slots.entry(key).or_insert_with(|| SlotState::new(owner))
}

/// Removes the entries whose owner is gone (the fallback entry is kept), returning their players to drop once the
/// caller has released its borrow of the map.
fn prune_dead_slots(slots: &mut HashMap<WindowKey, SlotState>) -> Vec<Rc<Player>> {
    let dead: Vec<WindowKey> =
        slots.iter().filter(|(key, state)| **key != WindowKey::default() && state.owner.upgrade().is_none()).map(|(key, _)| *key).collect();
    let mut players = Vec::new();
    for key in dead {
        if let Some(state) = slots.remove(&key) {
            players.extend(slot_players(state));
        }
    }
    players
}

/// Drops every slot entry whose owning window is gone, releasing its players.
fn prune_dead_slot_entries() {
    let players = SLOTS.with(|slots| prune_dead_slots(&mut slots.borrow_mut()));
    drop(players);
}

/// Forgets the slots of the window (or other object) that owns streams, releasing its players. The window calls
/// this from its destroy handler, so closing one window leaves every other window's player untouched.
pub fn release_window_slots(owner: &glib::Object) {
    let players = SLOTS.with(|slots| slots.borrow_mut().remove(&WindowKey::of(owner)).map(slot_players).unwrap_or_default());
    drop(players);
}

thread_local! {
    /// The shared players and current streams, keyed by owning window and slot kind.
    static SLOTS: RefCell<HashMap<WindowKey, SlotState>> = RefCell::new(HashMap::new());
    /// Whether the shared players render with OpenGL, as the preferences ask.
    static RENDER_WITH_OPENGL: Cell<bool> = const { Cell::new(false) };
}

/// Which shared player a stream plays through: the viewer's, or the browse view's previews'.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Slot {
    #[default]
    Viewer,
    Preview,
}

impl Slot {
    /// The shared player in this window's slot, made with `options` and the current mpv.conf, if it is still current.
    fn shared(self, key: WindowKey, options: &str, opengl: bool, generation: u64) -> Option<Rc<Player>> {
        SLOTS.with(|slots| {
            slots
                .borrow()
                .get(&key)
                .and_then(|state| state.entry_ref(self).shared.as_ref())
                .filter(|(made_with, made_opengl, made_at, _)| made_with == options && *made_opengl == opengl && *made_at == generation)
                .map(|(_, _, _, player)| player.clone())
        })
    }

    fn take_shared(self, key: WindowKey) -> Option<SharedPlayer> {
        SLOTS.with(|slots| {
            let mut slots = slots.borrow_mut();
            slots.get_mut(&key).and_then(|state| state.entry(self).shared.take())
        })
    }

    fn keep(self, key: WindowKey, owner: Option<&glib::Object>, player: SharedPlayer) {
        SLOTS.with(|slots| {
            let mut slots = slots.borrow_mut();
            slot_state_mut(&mut slots, key, owner).entry(self).shared.replace(player);
        });
    }

    /// The stream this window's slot player plays for.
    fn current(self, key: WindowKey) -> Option<MpvStream> {
        SLOTS.with(|slots| slots.borrow().get(&key).and_then(|state| state.entry_ref(self).current.upgrade()))
    }

    /// Points this window's slot at `stream`, returning the stream it pointed at before.
    fn replace_current(self, key: WindowKey, owner: Option<&glib::Object>, stream: glib::WeakRef<MpvStream>) -> glib::WeakRef<MpvStream> {
        SLOTS.with(|slots| {
            let mut slots = slots.borrow_mut();
            std::mem::replace(&mut slot_state_mut(&mut slots, key, owner).entry(self).current, stream)
        })
    }

    /// Forgets `stream` as this window's slot stream, if it still is: a stream stopped after another took its
    /// place clears nothing.
    fn clear_current(self, key: WindowKey, stream: &MpvStream) {
        SLOTS.with(|slots| {
            let mut slots = slots.borrow_mut();
            if let Some(state) = slots.get_mut(&key) {
                let entry = state.entry(self);
                if entry.current.upgrade().as_ref() == Some(stream) {
                    entry.current = glib::WeakRef::new();
                }
            }
        });
    }
}

/// Sets whether videos are rendered with OpenGL. The next video opened uses it.
pub fn set_render_with_opengl(on: bool) {
    RENDER_WITH_OPENGL.with(|flag| flag.set(on));
}

/// Calls `MpvStream::handle_events` on the main thread for the stream in `key`'s `slot`, once for any number of
/// calls made before it runs.
fn main_thread_waker(key: WindowKey, slot: Slot) -> impl Fn() + Send + Sync + 'static {
    let pending = Arc::new(AtomicBool::new(false));
    move || {
        if pending.swap(true, Ordering::AcqRel) {
            return;
        }
        let pending = pending.clone();
        glib::MainContext::default().invoke(move || {
            pending.store(false, Ordering::Release);
            if let Some(stream) = slot.current(key) {
                MpvStream::handle_events(&stream);
            }
        });
    }
}

/// A player that renders with OpenGL, if the preferences ask for one and it can be made.
fn gl_player(options: &str) -> Option<Player> {
    if !RENDER_WITH_OPENGL.with(Cell::get) {
        return None;
    }
    let made = gl::new_context().and_then(|context| Player::new(options, Some(context)));
    if let Err(err) = &made {
        eprintln!("rsimgv: mpv: could not render with OpenGL, so rendering in software: {err}");
    }
    made.ok()
}

/// The shared player in `key`'s `slot` made with `options` and the current mpv.conf, made now if there is none yet or
/// it was made with other options or an older mpv.conf. `owner` is recorded (weakly) with a new slot entry so it can
/// be pruned when the window goes; it is `None` for the fallback slot.
fn shared_player(key: WindowKey, owner: Option<&glib::Object>, slot: Slot, options: &str) -> Option<Rc<Player>> {
    prune_dead_slot_entries();
    let generation = config_generation();
    let opengl = RENDER_WITH_OPENGL.with(Cell::get);
    if let Some(player) = slot.shared(key, options, opengl, generation) {
        return Some(player);
    }
    // The old player goes first, so its IPC socket is free for the new one.
    let old = slot.take_shared(key);
    if let Some(stream) = slot.current(key) {
        stream.imp().player.take();
    }
    drop(old);
    // Preview players render in software at the size of a thumbnail, and do not take the viewer's IPC socket.
    let made = match slot {
        Slot::Viewer => gl_player(options).map_or_else(|| Player::new(options, None), Ok),
        Slot::Preview => Player::new_preview(options, None),
    };
    let mut player = match made {
        Ok(player) => player,
        Err(err) => {
            eprintln!("rsimgv: mpv: {err}");
            return None;
        }
    };
    player.set_wakeup(main_thread_waker(key, slot));
    // Frames are rendered on a thread of their own, and made into textures here.
    let id = player.id();
    player.start_renderer(move |frame| {
        glib::MainContext::default().invoke(move || {
            if let Some(stream) = slot.current(key) {
                stream.frame_rendered(id, frame);
            }
        });
    });
    player.observe_double(DURATION, "duration");
    player.observe_double(TIME_POS, "time-pos");
    player.observe_flag(EOF_REACHED, "eof-reached");
    player.observe_double(SPEED, "speed");
    player.observe_double(ESTIMATED_FPS, "estimated-vf-fps");
    let player = Rc::new(player);
    slot.keep(key, owner, (options.to_owned(), opengl, generation, player.clone()));
    Some(player)
}

/// How many frames one `frame-seek` may step at a time, so a huge bound does not flood the player.
const MAX_FRAME_STEPS: u64 = 1000;

impl MpvStream {
    /// Stops the video and lets go of the player, which stays alive for the next video. Nothing plays after this.
    pub fn stop(&self) {
        // A full-frame capture in flight will never be answered now either: put the display filters back in
        // the chain and tell its waiters, as the captures waiting on the player below are told.
        if self.imp().full_screenshot.replace(false) {
            self.imp().full_screenshot_awaiting.set(false);
            self.imp().full_screenshot_generation.set(self.imp().full_screenshot_generation.get().wrapping_add(1));
            if let Some(timer) = self.imp().full_screenshot_timer.take() {
                timer.remove();
            }
            self.imp().full_screenshot_interpolation.take();
            if let Some(player) = self.imp().player.borrow().as_ref() {
                player.restore_display_filters();
            }
            let waiting: Vec<_> = self.imp().full_screenshot_waiting.borrow_mut().drain(..).collect();
            for callback in waiting {
                callback(None);
            }
        }
        for timer in [self.imp().crop_timer.take(), self.imp().position_timer.take(), self.imp().resize_timer.take()].into_iter().flatten() {
            timer.remove();
        }
        self.imp().transition.take();
        // A capture still waiting on the player will never be answered now; tell its waiters, so none is left waiting.
        let mut pending: Vec<_> = self.imp().screenshot_pending.borrow_mut().drain(..).collect();
        pending.extend(self.imp().screenshot_held.borrow_mut().drain(..));
        for callback in pending {
            callback(None);
        }
        let Some(player) = self.imp().player.take() else { return };
        let _ = player.command(&["stop"]);
        // The player now plays for no stream, unless a later stream has already taken it over.
        self.imp().slot.get().clear_current(self.imp().key.get(), self);
    }

    /// A stream of the video in `path`, paused until it is played, loaded into the shared player made with the mpv
    /// command line options in `options`. It becomes the current stream. `None` if libmpv could not start.
    ///
    /// The stream plays through the fallback slot, shared by every caller that passes no owner, as streams did
    /// before slots were keyed by window. A window should use `for_path_in`, passing its own object, so its video
    /// plays independently of every other window's.
    pub fn for_path(path: &Path, options: &str) -> Option<Self> {
        Self::start_in(Slot::Viewer, None, path, options)
    }

    /// A stream of the video in `path` for the viewer of the window `owner` (the window itself, or anything that
    /// lives and dies with it, such as its media viewer), loaded into that window's own shared player, so two
    /// windows' videos play independently and closing one leaves the other untouched. Otherwise as `for_path`.
    pub fn for_path_in(owner: &glib::Object, path: &Path, options: &str) -> Option<Self> {
        Self::start_in(Slot::Viewer, Some(owner), path, options)
    }

    /// Makes the player the browse view's previews use ahead of the first preview, so starting it does not hold up the
    /// window. The player is kept for the previews that follow. Prefer `prewarm_preview_in` with the window, so
    /// each window prewarms its own preview player; this makes the fallback slot's.
    pub fn prewarm_preview(options: &str) {
        let _ = shared_player(WindowKey::default(), None, Slot::Preview, options);
    }

    /// Makes the preview player of the window `owner` ahead of its first preview, as `prewarm_preview` makes the
    /// fallback slot's.
    pub fn prewarm_preview_in(owner: &glib::Object, options: &str) {
        let _ = shared_player(WindowKey::of(owner), Some(owner), Slot::Preview, options);
    }

    /// A stream of the video in `path` for a browse view's preview, paused until it is played. It uses a player of its
    /// own, which is kept for the next preview, so it never takes over the viewer's video. `None` if libmpv could not
    /// start. It plays through the fallback slot; `for_preview_in` gives it the owning window's own preview player.
    pub fn for_preview(path: &Path, options: &str) -> Option<Self> {
        Self::start_in(Slot::Preview, None, path, options)
    }

    /// A preview stream for the window `owner`, using that window's own preview player, apart from every other
    /// window's previews and from the viewer's video. Otherwise as `for_preview`.
    pub fn for_preview_in(owner: &glib::Object, path: &Path, options: &str) -> Option<Self> {
        Self::start_in(Slot::Preview, Some(owner), path, options)
    }

    /// A stream of the video in `path` loaded into the shared player of `slot` for `owner`'s window (the fallback
    /// slot when `owner` is `None`). The stream learns its window key here, at construction, and every event and
    /// frame routing for it resolves through that key.
    fn start_in(slot: Slot, owner: Option<&glib::Object>, path: &Path, options: &str) -> Option<Self> {
        let key = owner.map(WindowKey::of).unwrap_or_default();
        let player = shared_player(key, owner, slot, options)?;
        let stream: Self = glib::Object::new();
        stream.imp().slot.set(slot);
        stream.imp().key.set(key);
        // The stream before lets go of the player, which now plays for this one.
        let previous = slot.replace_current(key, owner, stream.downgrade());
        if let Some(previous) = previous.upgrade() {
            previous.imp().player.take();
        }
        player.set_flag("pause", true);
        if let Err(err) = player.command(&["loadfile", &path.to_string_lossy(), "replace"]) {
            eprintln!("rsimgv: mpv: could not open {}: {err}", path.display());
            return None;
        }
        stream.imp().path.replace(path.to_path_buf());
        stream.imp().player.replace(Some(player));
        // Events may already be waiting, with no wakeup to come for them, so they are read now.
        let weak = stream.downgrade();
        glib::idle_add_local_once(move || {
            if let Some(stream) = weak.upgrade() {
                stream.handle_events();
            }
        });
        Some(stream)
    }

    /// Sets how the video is framed: cropped to its picture, and padded over a blurred copy of itself. The crop found for any
    /// video before is let go, and looked for again. The player is shared, so each stream sets this when it starts.
    pub fn set_framing(&self, framing: Framing) {
        let imp = self.imp();
        let backdrop_changed = imp.framing.get().backdrop != framing.backdrop;
        imp.framing.set(framing);
        self.sync_gl_backdrop();
        if backdrop_changed {
            self.update_backdrop();
        }
        self.invalidate_contents();
        // A held crop stays as it is; otherwise the crop is let go and looked for again.
        if !imp.crop_locked.get() {
            imp.crop.set(None);
            imp.crop_candidate.set(None);
            imp.crop_settled.set(0);
            imp.crop_looked_at.set(None);
        }
        self.apply_framing_filters();
        self.schedule_crop_check();
    }

    /// Overrides the aspect ratio the video is output at, or gives it its own when `aspect` is `None`. The filter goes
    /// after the crop, so it stretches the cropped picture rather than the video before the crop. The player is shared, so
    /// each stream sets this when it starts.
    pub fn set_aspect(&self, aspect: Option<(i32, i32)>) {
        let imp = self.imp();
        imp.aspect.set(aspect);
        self.apply_framing_filters();
        self.invalidate_contents();
    }

    /// The crop in use, if the picture is cropped.
    pub fn crop(&self) -> Option<CropRect> {
        self.imp().crop.get()
    }

    /// The file this stream plays, as the local path it was loaded from.
    pub fn path(&self) -> std::path::PathBuf {
        self.imp().path.borrow().clone()
    }

    /// The video's own size, once it has loaded.
    pub fn source_size(&self) -> Option<(i32, i32)> {
        self.imp().player.borrow().as_ref()?.source_size()
    }

    /// Keeps the cropped frame on screen at the place its crop occupied in the full picture, while the player removes
    /// the crop. Cleared when the player draws a new frame.
    pub fn begin_uncrop_preview(&self) {
        let imp = self.imp();
        if imp.frame.borrow().is_none() || imp.frame_fills.get() {
            return;
        }
        let (Some(source), Some(crop)) = (self.source_size(), imp.crop.get()) else { return };
        imp.transition.replace(Some(Transition { kind: TransitionKind::Uncrop, source, crop }));
        self.invalidate_contents();
    }

    /// Keeps the full frame on screen, cropped to `crop`, while the player puts the crop in place. Cleared when the
    /// player draws a new frame.
    pub fn begin_crop_preview(&self, crop: CropRect) {
        let imp = self.imp();
        if imp.frame.borrow().is_none() || imp.frame_fills.get() {
            return;
        }
        let Some(source) = self.source_size() else { return };
        imp.transition.replace(Some(Transition { kind: TransitionKind::Crop, source, crop }));
        self.invalidate_contents();
    }

    /// Looks for the picture within the bars of the frame being shown, once, and calls `done` with the crop it finds, or `None`
    /// when it finds none. The measurement is of the whole frame, whatever crop is in use.
    pub fn detect_crop(&self, done: impl FnOnce(Option<CropRect>) + 'static) {
        let imp = self.imp();
        let size = imp.player.borrow().as_ref().and_then(|player| player.source_size());
        let Some((width, height)) = size else {
            done(None);
            return;
        };
        let path = imp.path.borrow().clone();
        let seconds = imp.position.get() as f64 / MICROS;
        glib::spawn_future_local(async move {
            let rect = gio::spawn_blocking(move || measure_frames(CropMethod::Edges, &path, seconds, width, height)).await.ok().flatten();
            done(rect);
        });
    }

    /// Whether the crop in use is held rather than looked for again.
    pub fn crop_locked(&self) -> bool {
        self.imp().crop_locked.get()
    }

    /// Holds the crop in use, or `rect` if one is given, so it is not looked for again. `None` holds the whole frame.
    pub fn lock_crop(&self, rect: Option<CropRect>) {
        let imp = self.imp();
        if let Some(timer) = imp.crop_timer.take() {
            timer.remove();
        }
        imp.crop_locked.set(true);
        imp.crop.set(rect);
        imp.crop_candidate.set(None);
        self.apply_framing_filters();
        self.invalidate_contents();
    }

    /// Lets the crop be looked for again, starting now.
    pub fn unlock_crop(&self) {
        let imp = self.imp();
        imp.crop_locked.set(false);
        imp.crop_candidate.set(None);
        imp.crop_settled.set(0);
        imp.crop_looked_at.set(None);
        self.schedule_crop_check();
    }

    /// Looks for where to crop after the wait the last looks call for, in place of any look that is waiting. Nothing is looked
    /// for when the framing does not crop.
    fn schedule_crop_check(&self) {
        let imp = self.imp();
        if let Some(timer) = imp.crop_timer.take() {
            timer.remove();
        }
        if imp.crop_locked.get() || imp.framing.get().crop.is_none() {
            return;
        }
        let weak = self.downgrade();
        let timer = glib::timeout_add_local_once(crop_delay(imp.crop_settled.get()), move || {
            if let Some(stream) = weak.upgrade() {
                stream.imp().crop_timer.take();
                stream.look_for_crop();
            }
        });
        imp.crop_timer.replace(Some(timer));
    }

    /// Puts the filters the framing and the crop found call for in the player's chain.
    fn apply_framing_filters(&self) {
        let imp = self.imp();
        // While a full-frame capture has the display filters out, what belongs in the chain is worked out
        // from the kept state when the capture ends instead.
        if imp.full_screenshot.get() {
            return;
        }
        let Some(player) = imp.player.borrow().clone() else { return };
        let framing = imp.framing.get();
        let source = player.source_size();
        let full = || source.map(|(width, height)| CropRect { width: width & !1, height: height & !1, left: 0, top: 0 });
        let base = if framing.crop.is_some() {
            imp.crop.get().or_else(full)
        } else if framing.aspect.is_some() {
            full()
        } else {
            None
        };
        let crop = base
            .map(|rect| framing::with_aspect(rect, framing.aspect))
            .map(|rect| framing::trimmed(rect, framing.trim_pixels, source))
            // The shape and trim must not make a strip of the crop either. A crop the user holds is kept as it is.
            .filter(|rect| imp.crop_locked.get() || source.is_none_or(|source| framing::usable(*rect, source)));
        // The output aspect is set after the crop, so it stretches the picture that is left.
        let aspect = imp.aspect.get().and_then(|aspect| {
            let rect = crop.or_else(full)?;
            framing::aspect_sar(rect.width, rect.height, aspect).map(framing::aspect_filter)
        });
        let detector = !imp.crop_locked.get() && framing.crop == Some(CropMethod::CropDetect);
        player.set_framing_filters(detector, crop, aspect);
    }

    /// Looks for where to crop: asks the cropdetect filter, or measures a frame decoded from the file. The next look is set when
    /// this one is done. A paused video is the same frame, so it is looked at only when it has moved since the last look.
    fn look_for_crop(&self) {
        let imp = self.imp();
        if imp.full_screenshot.get() {
            // Nothing is looked for while the detector is out of the chain; the look is set again for when
            // the capture ends.
            self.schedule_crop_check();
            return;
        }
        if imp.crop_locked.get() {
            return;
        }
        let Some(player) = imp.player.borrow().clone() else { return };
        let Some(method) = imp.framing.get().crop else { return };
        let position = imp.position.get();
        if !imp.loaded.get() || (!self.is_playing() && imp.crop_looked_at.get() == Some(position)) || imp.crop_busy.get() {
            self.schedule_crop_check();
            return;
        }
        imp.crop_looked_at.set(Some(position));
        match method {
            // The answer comes back as an event.
            CropMethod::CropDetect => player.request_detected_crop(),
            CropMethod::Edges | CropMethod::Static | CropMethod::Across => {
                let Some((width, height)) = player.source_size() else {
                    self.schedule_crop_check();
                    return;
                };
                // A measurement takes a moment, so the next look waits for it.
                imp.crop_busy.set(true);
                let path = imp.path.borrow().clone();
                let seconds = position as f64 / MICROS;
                let weak = self.downgrade();
                glib::spawn_future_local(async move {
                    let rect = gio::spawn_blocking(move || measure_frames(method, &path, seconds, width, height)).await.ok().flatten();
                    let Some(stream) = weak.upgrade() else { return };
                    stream.imp().crop_busy.set(false);
                    stream.crop_measured(rect);
                });
            }
        }
    }

    /// Takes what a measurement of a frame found, if it found anything: crops to it if the measurement before agrees, so a
    /// frame that is dark for a moment does not crop the video.
    fn crop_measured(&self, rect: Option<CropRect>) {
        let imp = self.imp();
        if imp.crop_locked.get() {
            return;
        }
        if let Some(rect) = rect {
            let before = imp.crop_candidate.replace(Some(rect));
            if before.is_some_and(|before| framing::agree(before, rect)) {
                let size = imp.player.borrow().as_ref().and_then(|player| player.source_size());
                self.settle_crop(self.use_crop(rect, size));
            } else {
                imp.crop_settled.set(0);
            }
        }
        self.schedule_crop_check();
    }

    /// Takes what the cropdetect filter found, if it had found anything, and sets the next look.
    fn crop_detected(&self, rect: Option<CropRect>) {
        let imp = self.imp();
        if imp.crop_locked.get() || imp.framing.get().crop != Some(CropMethod::CropDetect) {
            return;
        }
        // Until the file has loaded, what the filter found is about the file before.
        if let Some(rect) = rect.filter(|_| imp.loaded.get()) {
            let size = imp.player.borrow().as_ref().and_then(|player| player.source_size());
            self.settle_crop(self.use_crop(rect, size));
        }
        self.schedule_crop_check();
    }

    /// Counts a look that found the crop as it was, which lengthens the wait for the next, or starts the wait over when the crop
    /// `changed`.
    fn settle_crop(&self, changed: bool) {
        let settled = &self.imp().crop_settled;
        settled.set(if changed { 0 } else { settled.get() + 1 });
    }

    /// Crops to `rect`, unless that is the video as it is, little different from the crop in use, or not a usable crop of
    /// it. A rectangle that covers the whole video takes the crop off. Whether the crop changed.
    fn use_crop(&self, rect: CropRect, source: Option<(i32, i32)>) -> bool {
        let imp = self.imp();
        // A crop found in a bar, a stray edge or a line of text can be a strip too thin to be a picture. It is left out, so
        // the crop in use, if any, stays.
        let Some((width, height)) = source.filter(|source| framing::usable(rect, *source)) else { return false };
        let whole = rect.left == 0 && rect.top == 0 && rect.width >= width && rect.height >= height;
        let next = (!whole).then_some(rect);
        let differs = match (imp.crop.get(), next) {
            (None, None) => false,
            (Some(old), Some(new)) => framing::changed(old, new),
            _ => true,
        };
        if differs {
            imp.crop.set(next);
            self.apply_framing_filters();
        }
        differs
    }

    /// Calls `callback` once the first frame is shown, from when the stream covers everything it is drawn into.
    pub fn connect_first_frame<F: Fn(&Self) + 'static>(&self, callback: F) -> glib::SignalHandlerId {
        self.connect_local("first-frame", false, move |values| {
            let stream = values[0].get::<MpvStream>().expect("stream argument");
            callback(&stream);
            None
        })
    }

    /// Whether a frame has been shown yet.
    pub fn has_frame(&self) -> bool {
        self.imp().frame.borrow().is_some()
    }

    /// Calls `callback` before each seek is sent to the player.
    pub fn connect_seek_requested<F: Fn(&Self) + 'static>(&self, callback: F) -> glib::SignalHandlerId {
        self.connect_local("seek-requested", false, move |values| {
            let stream = values[0].get::<MpvStream>().expect("stream argument");
            callback(&stream);
            None
        })
    }

    /// Sets the volume as a fraction of full, which can go above 1 where the stream's own volume stops.
    pub fn set_level(&self, level: f64) {
        let imp = self.imp();
        imp.level.set(Some(level));
        if let Some(player) = imp.player.borrow().as_ref() {
            player.set_double("volume", level * 100.0);
        }
    }

    /// Plays at `speed` times normal speed.
    pub fn set_speed(&self, speed: f64) {
        if let Some(player) = self.imp().player.borrow().as_ref() {
            self.imp().speed.set(Some(speed));
            player.set_double("speed", speed);
        }
    }

    /// Turns and mirrors the picture as `orientation` says.
    pub fn set_orientation(&self, orientation: Orientation) {
        self.imp().orientation.set(orientation);
        // While a full-frame capture has the display filters out, the turn is put in the chain again when it ends.
        if self.imp().full_screenshot.get() {
            return;
        }
        if let Some(player) = self.imp().player.borrow().as_ref() {
            player.set_orientation(orientation);
        }
    }

    /// The turn and mirror the picture is shown with.
    pub fn orientation(&self) -> Orientation {
        self.imp().orientation.get()
    }

    /// Zooms in on the video as `zoom` says, or shows all of it again.
    pub fn set_zoom(&self, zoom: Zoom) {
        let zoom = zoom.clamped();
        self.imp().zoom.set(zoom);
        if self.imp().full_screenshot.get() {
            return;
        }
        if let Some(player) = self.imp().player.borrow().as_ref() {
            player.set_zoom(zoom);
        }
    }

    /// How far the video is zoomed in, and where.
    pub fn zoom(&self) -> Zoom {
        self.imp().zoom.get()
    }

    /// Asks mpv for the current frame at the video's own size and calls `callback` with it when the reply
    /// comes back, or with `None` when there is no frame to capture. Asked without waiting, as waiting for
    /// the core on this thread can deadlock against a seek that is still landing (see
    /// `Player::screenshot_async`).
    pub fn screenshot_async(&self, callback: impl FnOnce(Option<gdk::Texture>) + 'static) {
        let Some(player) = self.imp().player.borrow().clone() else {
            callback(None);
            return;
        };
        // A capture asked for while a seek is still landing waits for it to land: asked for in that
        // window, the core can be left waiting on a frame the seek has yet to produce, and the capture
        // (and with the old synchronous form, the whole application) never came back. The frame it
        // catches is the seek's target's, which is also what a capture after a seek is asking for.
        if self.imp().seeking.get() {
            self.imp().screenshot_held.borrow_mut().push(Box::new(callback));
            return;
        }
        self.dispatch_screenshot(&player, Box::new(callback));
    }

    /// Asks for the current frame as the video is decoded and turned upright, with none of rsimgv's display
    /// filters applied: no framing crop, aspect, turn or mirror, zoom, interpolation or backdrop square-up.
    /// Subtitles are included as they are shown, and filters from the user's own mpv options stay.
    ///
    /// The display filters are taken out of the shared player's chain for the capture and put back after it,
    /// and the frame on screen stays the frame before until they are back. One capture runs at a time; one
    /// asked for while another is in flight follows it. `callback` is called with `None` when there is no
    /// frame to capture, or when the player does not answer within `FULL_SCREENSHOT_TIMEOUT`.
    pub fn screenshot_full_async(&self, callback: impl FnOnce(Option<gdk::Texture>) + 'static) {
        self.imp().full_screenshot_waiting.borrow_mut().push(Box::new(callback));
        if !self.imp().full_screenshot.get() {
            self.begin_full_screenshot();
        }
    }

    /// Begins the full-frame capture at the head of the queue: the display filters come out of the player's
    /// chain, and the capture follows when playback restarts with a frame decoded through the full chain.
    fn begin_full_screenshot(&self) {
        let imp = self.imp();
        imp.full_screenshot.set(true);
        imp.full_screenshot_awaiting.set(true);
        let generation = imp.full_screenshot_generation.get().wrapping_add(1);
        imp.full_screenshot_generation.set(generation);
        if imp.player.borrow().is_none() || !imp.loaded.get() {
            self.finish_full_screenshot(None);
            return;
        }
        let player = imp.player.borrow().clone().expect("checked above");
        player.suspend_display_filters();
        let weak = self.downgrade();
        let timer = glib::timeout_add_local_once(FULL_SCREENSHOT_TIMEOUT, move || {
            if let Some(stream) = weak.upgrade() {
                stream.imp().full_screenshot_timer.take();
                stream.finish_full_screenshot(None);
            }
        });
        imp.full_screenshot_timer.replace(Some(timer));
    }

    /// Asks the player for the full frame whose decoding playback restarted with, calling
    /// `finish_full_screenshot` with it. A reply that arrives after that capture timed out is let go.
    fn dispatch_full_screenshot(&self) {
        let generation = self.imp().full_screenshot_generation.get();
        let weak = self.downgrade();
        self.screenshot_async(move |texture| {
            if let Some(stream) = weak.upgrade() {
                if stream.imp().full_screenshot.get() && stream.imp().full_screenshot_generation.get() == generation {
                    stream.finish_full_screenshot(texture);
                }
            }
        });
    }

    /// Ends the full-frame capture in flight with `texture`: the display filters go back in the chain, what
    /// the kept state calls for is put there, the callback at the head of the queue is called, and the next
    /// capture queued behind it begins.
    fn finish_full_screenshot(&self, texture: Option<gdk::Texture>) {
        let imp = self.imp();
        if let Some(timer) = imp.full_screenshot_timer.take() {
            timer.remove();
        }
        if !imp.full_screenshot.replace(false) {
            return;
        }
        imp.full_screenshot_awaiting.set(false);
        imp.full_screenshot_generation.set(imp.full_screenshot_generation.get().wrapping_add(1));
        let interpolation = imp.full_screenshot_interpolation.take();
        if let Some(player) = imp.player.borrow().clone() {
            player.restore_display_filters();
            if let Some((label, filter)) = interpolation {
                let _ = player.set_interpolation_filter(&label, filter.as_deref());
            }
        }
        // What the kept state calls for now, which is the remembered filters unless they changed while the
        // capture was in flight and so were kept here instead of put in the chain.
        self.set_orientation(imp.orientation.get());
        self.set_zoom(imp.zoom.get());
        self.apply_framing_filters();
        self.sync_gl_backdrop();
        let callback = {
            let mut waiting = imp.full_screenshot_waiting.borrow_mut();
            if waiting.is_empty() { None } else { Some(waiting.remove(0)) }
        };
        if let Some(callback) = callback {
            callback(texture);
        }
        if !imp.full_screenshot_waiting.borrow().is_empty() {
            self.begin_full_screenshot();
        }
    }

    /// Issues one capture with the player, calling its callback with `None` at once if the command
    /// could not be queued, as no reply would then be coming for it.
    fn dispatch_screenshot(&self, player: &Rc<Player>, callback: Box<dyn FnOnce(Option<gdk::Texture>)>) {
        self.imp().screenshot_pending.borrow_mut().push(callback);
        if let Err(err) = player.screenshot_async() {
            eprintln!("rsimgv: mpv: could not capture a frame: {err}");
            // The command was never queued, so no reply is coming for the callback just pushed.
            let callback = self.imp().screenshot_pending.borrow_mut().pop();
            if let Some(callback) = callback {
                callback(None);
            }
        }
    }

    /// Issues the captures held back for a seek, now it has landed.
    fn flush_held_screenshots(&self) {
        let held: Vec<_> = self.imp().screenshot_held.borrow_mut().drain(..).collect();
        if held.is_empty() {
            return;
        }
        let Some(player) = self.imp().player.borrow().clone() else {
            for callback in held {
                callback(None);
            }
            return;
        };
        for callback in held {
            self.dispatch_screenshot(&player, callback);
        }
    }

    /// The video's chapters, in order; none when the file has none or has not loaded.
    pub fn chapters(&self) -> Vec<Chapter> {
        self.imp().chapters.borrow().clone()
    }

    /// How many times the chapters have been read, which changes when a file's have been, so a view of them can tell.
    pub fn chapters_generation(&self) -> u64 {
        self.imp().chapters_read.get()
    }

    /// The speed it plays at, as a multiple of normal.
    pub fn speed(&self) -> Option<f64> {
        self.imp().player.borrow().as_ref()?;
        self.imp().speed.get()
    }

    /// The refresh rate of the display the window is on, which mpv reads from the screen.
    pub fn display_fps(&self) -> Option<f64> {
        self.imp().player.borrow().as_ref()?.get_double("display-fps")
    }

    /// Puts `filter`, which is labelled `label`, after the other video filters in place of the one before, or takes that
    /// one out when it is `None`.
    pub fn set_interpolation_filter(&self, label: &str, filter: Option<&str>) -> Result<(), String> {
        let imp = self.imp();
        if imp.full_screenshot.get() {
            imp.full_screenshot_interpolation.replace(Some((label.to_owned(), filter.map(str::to_owned))));
            return Ok(());
        }
        let player = imp.player.borrow();
        let player = player.as_ref().ok_or("no player")?;
        player.set_interpolation_filter(label, filter)
    }

    /// Turns the video upright, by the rotation its decoder reports, or its container before there is a decoded frame,
    /// and gives it the orientation the user chose.
    fn apply_rotation(&self) {
        if let Some(player) = self.imp().player.borrow().as_ref() {
            let rotation = player.get_i64("video-dec-params/rotate").or_else(|| player.get_i64("current-tracks/video/demux-rotation"));
            player.set_rotation(rotation.unwrap_or(0));
            // While a full-frame capture has the display filters out, the turn and zoom are put in the chain
            // again when it ends; the upright filter above stays in either case.
            if self.imp().full_screenshot.get() {
                return;
            }
            player.set_orientation(self.imp().orientation.get());
            player.set_zoom(self.zoom());
        }
    }

    /// The frame rate the video's container declares, or the one mpv measures when it declares none.
    pub fn fps(&self) -> Option<f64> {
        self.imp().player.borrow().as_ref()?;
        self.imp().container_fps.get().or(self.imp().estimated_fps.get())
    }

    /// The number of the frame the player is showing, if it is known. mpv's estimate is used when it agrees with the
    /// position and frame rate; otherwise the position is used, as the estimate can stay at zero.
    pub fn frame_number(&self) -> Option<i64> {
        let imp = self.imp();
        let player = imp.player.borrow();
        let player = player.as_ref();
        let observed = player.and_then(|player| player.get_double("estimated-frame-number")).map(|frame| frame.round() as i64);
        let seconds = player
            .and_then(|player| player.get_double("time-pos"))
            .unwrap_or(imp.position.get() as f64 / MICROS);
        let fps = player
            .and_then(|player| player.get_double("container-fps"))
            .or(imp.container_fps.get())
            .or(imp.estimated_fps.get())
            .filter(|fps| *fps > 0.0);
        let by_time = fps.map(|fps| (seconds * fps).round().max(0.0) as i64);
        match (observed.filter(|frame| *frame >= 0), by_time) {
            (Some(observed), Some(by_time)) if (observed - by_time).abs() <= 2 => Some(observed),
            (_, Some(by_time)) => Some(by_time),
            (Some(observed), None) => Some(observed),
            (None, None) => None,
        }
    }

    /// Steps `frames` frames forward, or back when it is negative, and pauses as a frame step does. Returns whether
    /// the player took every step.
    pub fn step_frames(&self, frames: i64) -> bool {
        if frames == 0 {
            return true;
        }
        let Some(player) = self.imp().player.borrow().clone() else { return false };
        let command = if frames >= 0 { "frame-step" } else { "frame-back-step" };
        for _ in 0..frames.unsigned_abs().min(MAX_FRAME_STEPS) {
            if player.command(&[command]).is_err() {
                return false;
            }
        }
        true
    }

    /// Handles the events waiting from libmpv.
    fn handle_events(&self) {
        loop {
            let event = match self.imp().player.borrow().as_ref() {
                Some(player) => player.next_event(),
                None => return,
            };
            let Some(event) = event else { break };
            self.handle_event(event);
        }
        // Rendering waits while events do, so the render thread is told these have all been read.
        if let Some(player) = self.imp().player.borrow().as_ref() {
            player.wake_renderer();
        }
    }

    fn handle_event(&self, event: Event) {
        let imp = self.imp();
        match event {
            Event::FileLoaded => {
                imp.loaded.set(true);
                let (duration, has_audio) = match imp.player.borrow().as_ref() {
                    Some(player) => (
                        player.get_double("duration").map_or(0, |seconds| (seconds * MICROS) as i64),
                        player.get_i64("current-tracks/audio/id").is_some(),
                    ),
                    None => return,
                };
                imp.duration.set(duration);
                if let Some(player) = imp.player.borrow().as_ref() {
                    imp.chapters.replace(player.chapters());
                    imp.chapters_read.set(imp.chapters_read.get() + 1);
                }
                if let Some(player) = imp.player.borrow().as_ref() {
                    imp.container_fps.set(player.get_double("container-fps"));
                }
                self.apply_rotation();
                self.update_frame_size();
                self.apply_framing_filters();
                if !self.is_prepared() {
                    self.stream_prepared(has_audio, true, true, duration);
                }
                if let Some(player) = imp.player.borrow().as_ref() {
                    player.set_string("loop-file", if self.is_loop() { "inf" } else { "no" });
                    player.set_flag("mute", self.is_muted());
                    player.set_double("volume", imp.level.get().unwrap_or_else(|| self.volume()) * 100.0);
                    player.set_flag("pause", !self.is_playing());
                }
            }
            Event::Crop(found) => self.crop_detected(found),
            Event::Screenshot(frame) => {
                let texture = match frame {
                    Ok(frame) => {
                        let bytes = glib::Bytes::from_owned(frame.pixels);
                        Some(gdk::MemoryTexture::new(frame.width, frame.height, gdk::MemoryFormat::B8g8r8a8, &bytes, frame.stride).upcast())
                    }
                    Err(err) => {
                        eprintln!("rsimgv: mpv: could not capture a frame: {err}");
                        None
                    }
                };
                // Replies come back in the order they were asked for.
                let callback = {
                    let mut pending = self.imp().screenshot_pending.borrow_mut();
                    (!pending.is_empty()).then(|| pending.remove(0))
                };
                if let Some(callback) = callback {
                    callback(texture);
                }
            }
            // The speed stays across files.
            Event::Double(SPEED, speed) => imp.speed.set(speed),
            // Until its own file has loaded, what the player reports is about the file before.
            _ if !imp.loaded.get() => {}
            Event::VideoReconfig => {
                self.apply_rotation();
                self.update_frame_size();
            }
            Event::PlaybackRestart => {
                // The frame shown now was decoded with the display filters out for a full-frame capture, so
                // its capture can be asked for at last.
                if imp.full_screenshot_awaiting.replace(false) {
                    self.dispatch_full_screenshot();
                }
                // The output is configured for this file by now. A reconfiguration that came before the file counted as
                // loaded was skipped, and the size read at the load can be the previous video's, so it is read again.
                self.update_frame_size();
                // The frames before it were from before the seek.
                imp.backdrop_stale.set(true);
                if imp.seeking.replace(false) {
                    self.report_position(true);
                    self.seek_success();
                    self.flush_held_screenshots();
                }
            }
            Event::Double(ESTIMATED_FPS, fps) => imp.estimated_fps.set(fps),
            Event::Double(DURATION, Some(seconds)) => imp.duration.set((seconds * MICROS) as i64),
            Event::Double(TIME_POS, Some(seconds)) => {
                imp.position.set((seconds * MICROS) as i64);
                self.report_position(false);
            }
            Event::Flag(EOF_REACHED, Some(true)) => {
                if self.is_prepared() && !self.is_ended() {
                    // The end is reported at the position it reached.
                    self.report_position(true);
                    self.stream_ended();
                }
            }
            Event::EndFile { error: Some(message) } => {
                self.set_error(glib::Error::new(gtk::glib::FileError::Failed, &message));
            }
            _ => {}
        }
    }

    /// Tells GTK the position mpv last gave, at most once an interval, as it comes with every frame and each report updates the
    /// controls. A position held back is reported when the interval is up. `now` reports it at once, as a seek, a pause or the
    /// end needs.
    fn report_position(&self, now: bool) {
        let imp = self.imp();
        if !self.is_prepared() {
            return;
        }
        let wait = imp.position_at.get().map(|at| POSITION_INTERVAL.saturating_sub(at.elapsed()));
        if now || wait.is_none_or(|wait| wait.is_zero()) {
            if let Some(timer) = imp.position_timer.take() {
                timer.remove();
            }
            imp.position_at.set(Some(std::time::Instant::now()));
            self.update(imp.position.get());
        } else if imp.position_timer.borrow().is_none() {
            let weak = self.downgrade();
            let timer = glib::timeout_add_local_once(wait.unwrap_or_default(), move || {
                if let Some(stream) = weak.upgrade() {
                    stream.imp().position_timer.take();
                    stream.report_position(true);
                }
            });
            imp.position_timer.replace(Some(timer));
        }
    }

    /// Takes the video's display size, scaled down to the widest frame rendered, as the intrinsic size.
    fn update_frame_size(&self) {
        let imp = self.imp();
        let size = imp.player.borrow().as_ref().and_then(|player| Some((player.get_i64("dwidth")?, player.get_i64("dheight")?)));
        let Some((width, height)) = size else { return };
        let (width, height) = capped(width as i32, height as i32);
        if width <= 0 || height <= 0 || imp.frame_size.get() == (width, height) {
            return;
        }
        imp.frame_size.set((width, height));
        self.invalidate_size();
    }

    /// Sets the display's scale, so frames are rendered at device pixels. The next snapshot renders at the new size.
    pub fn set_scale(&self, scale: f64) {
        if self.imp().scale.replace(scale) != scale {
            self.sync_gl_backdrop();
            self.invalidate_contents();
        }
    }

    /// With OpenGL, has libmpv draw the backdrop into frames of the whole area, instead of it being made here from the frame.
    fn sync_gl_backdrop(&self) {
        let imp = self.imp();
        if imp.full_screenshot.get() {
            return;
        }
        let Some(player) = imp.player.borrow().clone().filter(|player| player.uses_gl()) else { return };
        let backdrop = imp.framing.get().backdrop;
        player.set_gl_backdrop(backdrop, imp.scale.get().max(1.0));
        imp.frame_fills.set(backdrop.is_some());
    }

    /// Has the picture rendered at the size it is shown at in the area `width` by `height`, in device pixels (or at its own
    /// size, if it is small), when that has changed. Mpv draws its OSD at the size it renders, so rendering at the video's size
    /// and scaling it up would blur the text; the OSD sits in the picture's corner.
    fn fit_render(&self, width: f64, height: f64) {
        let imp = self.imp();
        let scale = imp.scale.get().max(1.0);
        let area_changed = imp.area.replace((width, height)) != (width, height);
        // The frame is the picture alone, as big as fits the area, so no pixels are rendered or uploaded for the bars round it.
        let (width, height) = match imp.frame_size.get() {
            _ if imp.frame_fills.get() => (width, height),
            (video_width, video_height) if video_width > 0 && video_height > 0 => {
                let (_, _, fitted_width, fitted_height) = framing::fitted(width, height, f64::from(video_width), f64::from(video_height));
                (fitted_width, fitted_height)
            }
            _ => (width, height),
        };
        let (width, height) = capped((width * scale).round().max(1.0) as i32, (height * scale).round().max(1.0) as i32);
        // A small video is not rendered bigger than it is.
        let (width, height) = match imp.frame_size.get() {
            _ if imp.frame_fills.get() => (width, height),
            (own_width, own_height) if own_width > 0 && own_width <= OWN_SIZE_MAX_WIDTH && own_width < width => (own_width, own_height),
            _ => (width, height),
        };
        if width <= 0 || height <= 0 || !self.is_prepared() {
            return;
        }
        if imp.render_size.get() == (width, height) {
            // Back at the size rendered, so there is nothing to wait for.
            if let Some(timer) = imp.resize_timer.take() {
                timer.remove();
            }
            // The frame is as it was, but the strips round it are not.
            if area_changed {
                self.update_backdrop();
            }
            return;
        }
        imp.wanted_size.set((width, height));
        if area_changed {
            self.update_backdrop();
        }
        // Rendering with OpenGL costs too little to wait for the size to settle.
        let uses_gl = imp.player.borrow().as_ref().is_some_and(|player| player.uses_gl());
        let settling = !uses_gl && imp.frame.borrow().is_some() && imp.resized_at.get().is_some_and(|at| at.elapsed() < RESIZE_SETTLE);
        if !settling {
            self.render_wanted();
            return;
        }
        if let Some(timer) = imp.resize_timer.take() {
            timer.remove();
        }
        let weak = self.downgrade();
        let timer = glib::timeout_add_local_once(RESIZE_SETTLE, move || {
            if let Some(stream) = weak.upgrade() {
                stream.imp().resize_timer.take();
                stream.render_wanted();
            }
        });
        imp.resize_timer.replace(Some(timer));
    }

    /// Renders at the size wanted, now.
    fn render_wanted(&self) {
        let imp = self.imp();
        imp.render_size.set(imp.wanted_size.get());
        imp.resized_at.set(Some(std::time::Instant::now()));
        imp.backdrop_stale.set(true);
        if let Some(player) = imp.player.borrow().as_ref() {
            player.render_at(imp.render_size.get().0, imp.render_size.get().1);
        }
    }

    /// Makes the backdrop from the latest frame, on a worker thread, and draws it when it is done. Only one is made at a time. With
    /// none to show yet it is made now, so the strips round the first frame are not left bare.
    fn update_backdrop(&self) {
        let imp = self.imp();
        let Some(backdrop) = imp.framing.get().backdrop else {
            imp.backdrop.borrow_mut().clear();
            return;
        };
        let Some(frame) = imp.last_frame.borrow().clone() else { return };
        let area = imp.area.get();
        if area.0 <= 0.0 || area.1 <= 0.0 || frame.1 <= 0 || frame.2 <= 0 {
            return;
        }
        if imp.backdrop_busy.get() {
            imp.backdrop_again.set(true);
            return;
        }
        imp.backdrop_stale.set(false);
        let scale = imp.scale.get().max(1.0);
        let mut scratch = imp.blur_scratch.take();
        if imp.backdrop.borrow().is_empty() {
            let pieces = make_backdrop(&frame, area, scale, backdrop, &mut scratch);
            imp.blur_scratch.replace(scratch);
            self.backdrop_made(pieces);
            return;
        }
        imp.backdrop_busy.set(true);
        let weak = self.downgrade();
        glib::spawn_future_local(async move {
            let made = gio::spawn_blocking(move || {
                let pieces = make_backdrop(&frame, area, scale, backdrop, &mut scratch);
                (pieces, scratch)
            })
            .await
            .ok();
            let Some(stream) = weak.upgrade() else { return };
            let imp = stream.imp();
            imp.backdrop_busy.set(false);
            if let Some((pieces, scratch)) = made {
                imp.blur_scratch.replace(scratch);
                // It may have been turned off meanwhile.
                if imp.framing.get().backdrop.is_some() {
                    stream.backdrop_made(pieces);
                    stream.invalidate_contents();
                }
            }
            if imp.backdrop_again.replace(false) {
                stream.update_backdrop();
            }
        });
    }

    /// Makes textures of the pieces of a backdrop, to draw from now on.
    fn backdrop_made(&self, pieces: Vec<(Vec<u8>, usize, usize)>) {
        let imp = self.imp();
        let textures = pieces.into_iter().map(|(pixels, width, height)| {
            let bytes = glib::Bytes::from_owned(pixels);
            gdk::MemoryTexture::new(width as i32, height as i32, gdk::MemoryFormat::B8g8r8x8, &bytes, width * 4).upcast()
        });
        imp.backdrop.replace(textures.collect());
        imp.backdrop_at.set(Some(std::time::Instant::now()));
    }

    /// Shows a frame the render thread rendered for the player with `player_id`, unless that is not the player any more.
    fn frame_rendered(&self, player_id: u64, frame: RenderedFrame) {
        let imp = self.imp();
        if imp.player.borrow().as_ref().map(|player| player.id()) != Some(player_id) {
            return;
        }
        let RenderedFrame { image, width, height, ticket } = frame;
        let texture: gdk::Texture = match image {
            FrameImage::Memory(pixels) => {
                let bytes = glib::Bytes::from_owned(pixels);
                let texture = gdk::MemoryTexture::new(width, height, gdk::MemoryFormat::B8g8r8x8, &bytes, width as usize * 4);
                imp.last_frame.replace(Some((bytes, width, height)));
                texture.upcast()
            }
            FrameImage::Gl(frame) => frame.into_texture(),
        };
        // The render thread may render the next frame now.
        drop(ticket);
        // A frame rendered while a full-frame capture has the display filters out is not shown: the frame
        // before stays on screen until the filters are back and a frame rendered with them arrives.
        if imp.full_screenshot.get() {
            return;
        }
        let backdrop_due = !imp.backdrop_busy.get() && imp.backdrop_at.get().is_none_or(|at| at.elapsed() >= BACKDROP_INTERVAL);
        if imp.framing.get().backdrop.is_some() && (imp.backdrop_stale.get() || backdrop_due) {
            self.update_backdrop();
        }
        let first = imp.frame.replace(Some(texture)).is_none();
        imp.transition.take();
        self.invalidate_contents();
        if first {
            self.emit_by_name::<()>("first-frame", &[]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_backdrop_is_made_for_each_bare_strip_at_an_eighth_of_its_size() {
        let frame = (glib::Bytes::from_owned(vec![200u8; 100 * 100 * 4]), 100, 100);
        let backdrop = Backdrop { zoom: 1.0, blur: 8, dim: 0.5 };
        let mut scratch = Vec::new();
        let pieces = make_backdrop(&frame, (200.0, 100.0), 1.0, backdrop, &mut scratch);
        let sizes: Vec<(usize, usize)> = pieces.iter().map(|(_, width, height)| (*width, *height)).collect();
        assert_eq!(sizes, [(7, 13), (7, 13)]);
        assert!(pieces.iter().all(|(pixels, width, height)| pixels.len() == width * height * 4 && pixels[0] == 100));
        // A picture that fills the area leaves no strips.
        assert!(make_backdrop(&frame, (100.0, 100.0), 1.0, backdrop, &mut scratch).is_empty());
    }

    #[test]
    fn the_wait_for_the_crop_doubles_up_to_a_longest() {
        let seconds: Vec<u64> = (0..7).map(|settled| crop_delay(settled).as_secs()).collect();
        assert_eq!(seconds, [1, 2, 4, 8, 8, 8, 8]);
    }

    #[test]
    fn slot_entries_are_made_per_window_and_not_remade() {
        let mut slots: HashMap<WindowKey, SlotState> = HashMap::new();
        let first = slot_state_mut(&mut slots, WindowKey(7), None);
        // The viewer and preview entries of one window are distinct slots.
        first.viewer.current = glib::WeakRef::new();
        let same = slot_state_mut(&mut slots, WindowKey(7), None);
        assert!(same.viewer.current.upgrade().is_none() && same.preview.shared.is_none());
        // A second window gets an entry of its own, and the first entry is untouched.
        let other = slot_state_mut(&mut slots, WindowKey(9), None);
        other.preview.current = glib::WeakRef::new();
        assert_eq!(slots.len(), 2);
        let first = &slots[&WindowKey(7)];
        assert!(first.viewer.current.upgrade().is_none() && first.preview.current.upgrade().is_none());
    }

    #[test]
    fn pruning_removes_only_the_entries_whose_owner_is_gone() {
        // `SlotState::new(None)` records no owner, so its weak reference is already dead: an entry under a real
        // key (a destroyed window that was never released) is pruned, while the fallback entry is always kept.
        let mut slots: HashMap<WindowKey, SlotState> = HashMap::new();
        slot_state_mut(&mut slots, WindowKey(7), None);
        slot_state_mut(&mut slots, WindowKey::default(), None);
        assert!(prune_dead_slots(&mut slots).is_empty());
        assert!(slots.contains_key(&WindowKey::default()) && !slots.contains_key(&WindowKey(7)));
    }
}
