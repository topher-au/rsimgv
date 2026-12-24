//! The media viewer: one picture or video filling the window on black, under a header bar with the Back button,
//! the file name and its place in the folder, zoom and fit buttons, fullscreen, and a pin. In fullscreen the
//! header floats over the picture and shows only while the pointer is near the top, unless pinned. A video's control bar floats
//! along the bottom and shows only while the pointer is near it. Left and right step through the pictures
//! and videos of the folder, Escape goes back, and space plays or pauses a video; these keys are bindings,
//! see `keybindings`.

use std::cell::{Cell, OnceCell, RefCell};
use std::rc::Rc;

use gtk::glib::prelude::StaticType;
use gtk::glib::subclass::Signal;
use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{gdk, gio, glib};

use super::drag;
use super::image_canvas::{Fit, ImageCanvas, OriginalFocus, Placement, Scaling};
use super::image_edit;
use crate::media::edit::{self, Raster};
use crate::storage::favourites::{is_favourite, Favourites};
use crate::storage::file_settings::FileSettings;
use crate::storage::video_crops::VideoCrops;
use crate::storage::watch_history::{format_duration, rating_text, WatchHistory};
use crate::fs::thumbnail::Thumbnails;
use crate::media::orientation::Orientation;
use crate::media::resample::ResizeFilter;
use crate::fs::metadata::MediaInfo;
use crate::fs::thumbnail::Pixels;
use super::media_controls::{scaled_time, MediaControls};
use crate::media::chapters;
use super::crop_editor::{CropEditor, CropFraction};
use super::overlay_split_view::OverlaySplitView;
use crate::mpv::framing::{CropRect, Framing};
use super::backdrop::Backdrop;
use super::media_overlay::{clock, fraction, Frame, MediaOverlay};
use crate::overlay::{Layout, Trigger, TRIGGERS};
use super::thumbnail_bar::{LabelDisplay, ThumbnailBar};
use crate::vfs::{self, Location};

mod timed_settings;

const MICROS: f64 = 1_000_000.0;

/// When the zoom level is shown: always, never, or only once the user has zoomed the picture.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ZoomIndicator {
    On,
    Off,
    #[default]
    Auto,
}

impl ZoomIndicator {
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "on" => Some(ZoomIndicator::On),
            "off" => Some(ZoomIndicator::Off),
            "auto" => Some(ZoomIndicator::Auto),
            _ => None,
        }
    }
}

/// The item the viewer shows: its path, its size in pixels, and for a video, its playback.
pub struct ShownItem {
    pub path: Location,
    pub width: i32,
    pub height: i32,
    pub playback: Option<Playback>,
    pub state: ViewState,
}

/// How the viewer shows the item: its turn, mirror and zoom, and the modes that are on. A field is `None` when it does
/// not apply to the item, such as the volume of a picture.
pub struct ViewState {
    /// A video that is playing, rather than paused or ended.
    pub playing: Option<bool>,
    /// The volume of the video, as a percentage of full: 100 is full and 200 is the loudest.
    pub volume: Option<f64>,
    pub muted: Option<bool>,
    /// Whether the video plays again when it ends.
    pub repeat: bool,
    /// Whether the slideshow runs.
    pub slideshow: bool,
    /// The clockwise turn from how the file has it, in degrees.
    pub rotation: u16,
    /// Whether the picture is mirrored left to right before it is turned.
    pub mirrored: bool,
    /// How far a video is zoomed in: 1 shows all of it.
    pub zoom: Option<f64>,
    /// The fit mode of a picture; `None` once it is zoomed by hand, or for a video.
    pub fit: Option<&'static str>,
    /// The scale a picture is drawn at, relative to its own size.
    pub scale: Option<f64>,
}

/// A video's playback, in seconds and frames per second. A value is `None` when it is not known.
pub struct Playback {
    pub position: f64,
    pub duration: Option<f64>,
    pub fps: Option<f64>,
    pub speed: Option<f64>,
}

/// How much a volume key changes the volume, as a fraction of full.
pub const VOLUME_STEP: f64 = 0.05;

/// The loudest the volume goes, as a fraction of full: the scale runs to 200%.
pub const MAX_VOLUME: f64 = 2.0;

/// The share of the viewer's height, from its bottom edge, where a video's controls appear.
const REVEAL_FRACTION: f64 = 0.2;

/// The space kept between the video controls and the edge of the frame, and how far from their left and right edges they
/// are grabbed to change their width, in pixels.
const CONTROLS_EDGE: f64 = 12.0;
const CONTROLS_GRAB: f64 = 14.0;
/// How far around the controls the pointer brings them up, in pixels.
const CONTROLS_REVEAL_MARGIN: f64 = 48.0;
/// The narrowest the controls are made by dragging, as a share of the frame's width.
const CONTROLS_MIN_WIDTH: f64 = 0.2;

/// Where the video controls sit over the frame, and how wide they are.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ControlsLayout {
    /// Whether the controls stay where they are, rather than being dragged.
    pub locked: bool,
    /// The centre of the controls, as a share of the frame's width and height.
    pub x: f64,
    pub y: f64,
    /// Their width as a share of the frame's width, or 0 for the width they need.
    pub width: f64,
}

impl Default for ControlsLayout {
    fn default() -> Self {
        Self { locked: true, x: 0.5, y: 0.92, width: 0.0 }
    }
}

/// How wide the controls are in a frame `frame_width` wide, when they need `natural` pixels and at least `minimum`:
/// never narrower than the minimum the content needs (a dragged-in width below it would squeeze the buttons), and
/// never wider than the room the frame leaves, which is the minimum itself when even that does not fit.
fn controls_width(frame_width: f64, minimum: f64, natural: f64, layout: &ControlsLayout) -> f64 {
    let room = (frame_width - 2.0 * CONTROLS_EDGE).max(1.0);
    let width = if layout.width > 0.0 { frame_width * layout.width } else { natural };
    width.max(minimum.min(room)).min(room)
}

/// The left and top of controls `size` big in a frame `frame` big, centred where the layout says and kept within the frame.
fn controls_origin(frame: (f64, f64), size: (f64, f64), layout: &ControlsLayout) -> (f64, f64) {
    let place = |frame: f64, size: f64, centre: f64| {
        let most = (frame - size - CONTROLS_EDGE).max(CONTROLS_EDGE);
        (frame * centre - size / 2.0).clamp(CONTROLS_EDGE, most)
    };
    (place(frame.0, size.0, layout.x), place(frame.1, size.1, layout.y))
}

/// What dragging the controls changes.
#[derive(Debug, Clone, Copy)]
enum ControlsDrag {
    Move,
    ResizeLeft,
    ResizeRight,
}

/// How near, in seconds, a video's start or end its position must be to start it from the beginning next time.
const POSITION_MARGIN: f64 = 2.0;

/// How long after a skip the overlay shows where it went, rather than where the video is, which lags behind it.
const SEEK_SETTLE: std::time::Duration = std::time::Duration::from_millis(400);
/// The most heat a part of a video has.
const HEAT_MAX: f64 = 100.0;
/// How long the video controls stay up after a skip.
const SKIP_PEEK: std::time::Duration = std::time::Duration::from_millis(2000);
/// How long the playback speed has to stay put before SVP is rebuilt for it, as each rebuild holds up the video.
const SVP_SPEED_SETTLE: std::time::Duration = std::time::Duration::from_millis(300);
/// How long a screenshot may wait for the player before it gives up, as its reply should come with the next frame.
const SCREENSHOT_WAIT: std::time::Duration = std::time::Duration::from_secs(60);
/// How long one capture at a timestamp may wait for its seek to land and its frame to come back.
const TIMESTAMP_STEP_WAIT: std::time::Duration = std::time::Duration::from_secs(20);
/// How long every capture at a timestamp together may take.
const TIMESTAMP_ALL_WAIT: std::time::Duration = std::time::Duration::from_secs(110);
/// How long a temporary stream may take to load its file before its captures are given up.
const TIMESTAMP_LOAD_WAIT: std::time::Duration = std::time::Duration::from_secs(30);
/// How long, in milliseconds, a video waits to start by default after the viewer steps to it.
const DEFAULT_VIDEO_START_DELAY: u64 = 150;

/// The pictures decoded ahead of the item shown, at most this many.
const PREFETCHED: usize = 2;

/// Decodes the picture at `path` on a worker thread, so the window stays responsive. `None` if it cannot be read.
/// With `prefer_upscaled`, an upscaled copy of the picture is decoded instead, if there is one. The flag returned is
/// whether it is the copy that was decoded.
async fn decode_picture(path: Location, prefer_upscaled: bool) -> Option<(Pixels, bool)> {
    let work = path.clone();
    let decoded = gio::spawn_blocking(move || {
        if prefer_upscaled {
            if let Some(copy) = crate::storage::upscaled::find(&work) {
                match Pixels::from_file(&Location::local(&copy)) {
                    Ok(pixels) => return Ok((pixels, true)),
                    Err(err) => eprintln!("rsimgv: could not open {}: {err}", copy.display()),
                }
            }
        }
        Pixels::from_file(&work).map(|pixels| (pixels, false))
    })
    .await
    .ok()?;
    match decoded {
        Ok(decoded) => Some(decoded),
        Err(err) => {
            eprintln!("rsimgv: could not open {}: {err}", path.display());
            None
        }
    }
}

/// Whether `path` is a video, judged by its content type.
pub fn is_video(path: &Location) -> bool {
    gio::content_type_guess(Some(std::path::Path::new(&path.name())), None::<&[u8]>).0.starts_with("video/")
}

/// How near, in pixels, the pointer must come to the window's edge to show the thumbnail bar.
const BAR_EDGE_ZONE: f64 = 8.0;

/// How far, in pixels, past the shown thumbnail bar's inner edge the pointer can go before it hides.
const BAR_BUFFER: f64 = 32.0;

/// How long, in milliseconds, the thumbnail bar waits after the pointer moves away before it hides.
const BAR_HIDE_MS: u64 = 2000;

/// How long, in milliseconds, the thumbnail bar slides in or out.
const BAR_SLIDE_MS: u32 = 250;

/// How long, in milliseconds, the thumbnail bar stays shown when it is turned on.
const BAR_PEEK_MS: u64 = 1500;
/// How long the pointer stays still before it is hidden, when the cursor is set to hide.
const CURSOR_HIDE_MS: u64 = 1500;

/// Which of a file's settings the viewer keeps for it and applies when the file is shown again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Remember {
    /// Whether anything is kept for a file at all.
    pub enabled: bool,
    pub position: bool,
    pub speed: bool,
    pub volume: bool,
    pub aspect: bool,
    pub rotation: bool,
    pub zoom: bool,
    /// Where a zoomed picture is panned to, which only means something with the zoom it goes with.
    pub pan: bool,
}

impl Default for Remember {
    fn default() -> Self {
        Self { enabled: true, position: true, speed: true, volume: false, aspect: true, rotation: false, zoom: true, pan: true }
    }
}

impl Remember {
    /// Whether the file setting `key` is kept.
    fn keeps(&self, key: &str) -> bool {
        self.enabled
            && match key {
                "position" => self.position,
                "speed" => self.speed,
                "volume" | "muted" => self.volume,
                "aspect" => self.aspect,
                "rotation" | "mirrored" => self.rotation,
                "fit" | "zoom" => self.zoom,
                "pan-x" | "pan-y" => self.zoom && self.pan,
                _ => true,
            }
    }
}

/// The settings that decide what is counted in the viewing history, and whether its totals are shown.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HistorySettings {
    /// Whether new views are counted.
    pub enabled: bool,
    /// Whether pictures are counted, and how long one must stay on screen to count.
    pub images: bool,
    pub image_seconds: i32,
    /// Whether videos are counted, and how much of one must play to count: either `video_seconds` of it, or
    /// `video_percent` of its length.
    pub videos: bool,
    pub video_seconds: i32,
    pub video_percent: i32,
    /// Whether a paused video keeps adding to its watch time while the window has focus.
    pub count_paused: bool,
    /// Whether the parts of a video that are watched are tracked and shown on the position slider.
    pub heatmap: bool,
    /// How much of a part of a video a visit has to watch, as a percentage, before the time it spent there counts, and
    /// how much heat a part gains each time it is watched through.
    pub heatmap_min_percent: i32,
    pub heatmap_per_play: i32,
    /// Whether the views and time watched for the item shown are shown in the status bar and overlays.
    pub show_stats: bool,
}

impl HistorySettings {
    /// The share of a part of a video, from 0 to 1, that a visit has to watch before the time it spent there counts.
    fn heatmap_min_watched(&self) -> f64 {
        f64::from(self.heatmap_min_percent.clamp(1, 100)) / 100.0
    }
}

impl Default for HistorySettings {
    fn default() -> Self {
        Self {
            enabled: true,
            images: true,
            image_seconds: 5,
            videos: true,
            video_seconds: 20,
            video_percent: 10,
            count_paused: true,
            heatmap: true,
            heatmap_min_percent: 25,
            heatmap_per_play: 10,
            show_stats: true,
        }
    }
}

/// How often the in-app watch timer adds up the time the item has been watched.
const WATCH_TICK: std::time::Duration = std::time::Duration::from_millis(250);

/// The longest a single tick can add, so a suspended application does not count its sleep as watching.
const WATCH_TICK_MAX: f64 = 1.0;

/// The largest jump in playback position one tick accepts as watched. A larger jump is a seek, not time spent watching.
/// It is generous enough for the fastest playback speed.
const WATCH_MEDIA_STEP_MAX: f64 = 5.0;

/// How much of the shown item has been watched in this visit, and whether it has become a view.
#[derive(Debug, Clone, Copy, Default)]
struct WatchSession {
    /// The time spent watching, in seconds, measured by the application rather than by the media backend.
    seconds: f64,
    /// The part of the video that has actually played in this visit, in seconds of its own length, ignoring seeks.
    media_seconds: f64,
    /// The real time the video has spent playing in this visit, in seconds, whatever the playback speed.
    playing_seconds: f64,
    /// Where the video was when the timer last looked, to tell playing from a seek.
    last_position: Option<f64>,
    /// Whether the item has been watched long enough, or far enough, to count as a view.
    counted: bool,
}

/// The framing a crop editor found when it opened, so it can be put back if the edit is cancelled.
#[derive(Clone, Copy)]
struct CropEdit {
    framing: Framing,
    locked: bool,
    crop: Option<CropRect>,
    /// The zoom the video had, which is let go while the crop is dragged over the whole picture.
    zoom: crate::media::zoom::Zoom,
}

/// How many earlier pictures the editor keeps for undo.
const MAX_UNDO_STEPS: usize = 32;

/// The picture being edited: its pixels and the changes made in this editing session, for undo and redo.
struct EditState {
    raster: Raster,
    undo: Vec<Raster>,
    redo: Vec<Raster>,
    /// Set once the oldest undo step has been dropped, so the picture is known to differ from the file even after
    /// every remaining change has been undone.
    truncated: bool,
}

impl EditState {
    fn new(raster: Raster) -> Self {
        Self { raster, undo: Vec::new(), redo: Vec::new(), truncated: false }
    }

    /// Whether the picture now differs from the file it was opened from.
    fn dirty(&self) -> bool {
        self.truncated || !self.undo.is_empty()
    }

    fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    /// Makes `raster` the current picture, keeping the one before it for undo and dropping any redo steps.
    fn record(&mut self, raster: Raster) {
        let previous = std::mem::replace(&mut self.raster, raster);
        self.undo.push(previous);
        if self.undo.len() > MAX_UNDO_STEPS {
            self.undo.remove(0);
            self.truncated = true;
        }
        self.redo.clear();
    }

    fn undo(&mut self) -> Option<Raster> {
        let previous = self.undo.pop()?;
        let current = std::mem::replace(&mut self.raster, previous);
        self.redo.push(current);
        Some(self.raster.clone())
    }

    fn redo(&mut self) -> Option<Raster> {
        let next = self.redo.pop()?;
        let current = std::mem::replace(&mut self.raster, next);
        self.undo.push(current);
        Some(self.raster.clone())
    }
}

/// How the picture looked before edit mode was entered, to put back if the edit is cancelled.
struct EditOriginal {
    texture: gdk::Texture,
    orientation: Orientation,
    placement: Placement,
}

/// A field of the crop toolbar.
#[derive(Clone, Copy)]
enum CropField {
    X,
    Y,
    Width,
    Height,
}

/// The settings changes that save how `orientation` turns and mirrors what is shown.
fn orientation_settings(orientation: Orientation) -> Vec<(&'static str, Option<serde_yaml_ng::Value>)> {
    vec![
        ("rotation", (orientation.degrees() != 0).then(|| orientation.degrees().into())),
        ("mirrored", orientation.is_mirrored().then(|| true.into())),
    ]
}

/// The orientation saved in `settings`, if there is one.
fn saved_orientation(settings: &FileSettings) -> Option<Orientation> {
    let (degrees, mirrored) = (settings.get_f64("rotation"), settings.get_bool("mirrored"));
    (degrees.is_some() || mirrored.is_some()).then(|| Orientation::from_parts(mirrored.unwrap_or(false), degrees.unwrap_or(0.0)))
}

/// The settings changes that keep where `media` was left: its position, unless it is near its start or end, and
/// its speed, unless it is normal.
fn video_settings(media: &gtk::MediaStream) -> Vec<(&'static str, Option<serde_yaml_ng::Value>)> {
    let position = media.timestamp() as f64 / 1_000_000.0;
    let duration = media.duration() as f64 / 1_000_000.0;
    let mid_way = media.is_prepared()
        && !media.is_ended()
        && position > POSITION_MARGIN
        && (duration <= 0.0 || position < duration - POSITION_MARGIN);
    let speed = media.downcast_ref::<crate::mpv::MpvStream>().and_then(crate::mpv::MpvStream::speed);
    let mut changes = vec![("position", mid_way.then(|| position.into()))];
    // Only the mpv player knows its speed; with GTK's, the saved speed is left as it is.
    if let Some(speed) = speed {
        changes.push(("speed", ((speed - 1.0).abs() > 1e-6).then(|| speed.into())));
    }
    changes
}

/// The file settings that hold a locked crop: whether it is locked, then its rectangle.
const CROP_KEYS: [&str; 4] = ["crop-width", "crop-height", "crop-left", "crop-top"];

/// The crop saved for a file that has one locked. `Some(None)` is a locked whole frame.
fn saved_crop(settings: &FileSettings) -> Option<Option<crate::mpv::framing::CropRect>> {
    if !settings.get_bool("crop-locked").unwrap_or(false) {
        return None;
    }
    let rect = (|| {
        Some(crate::mpv::framing::CropRect {
            width: settings.get_i64(CROP_KEYS[0])? as i32,
            height: settings.get_i64(CROP_KEYS[1])? as i32,
            left: settings.get_i64(CROP_KEYS[2])? as i32,
            top: settings.get_i64(CROP_KEYS[3])? as i32,
        })
    })();
    Some(rect)
}

/// Whether a click is the second of a double click within the system's double-click time.
fn is_double_click(last: &Cell<Option<std::time::Instant>>) -> bool {
    let now = std::time::Instant::now();
    let millis = gtk::Settings::default().map_or(400, |settings| settings.gtk_double_click_time().max(1));
    let within = std::time::Duration::from_millis(u64::try_from(millis).unwrap_or(400));
    match last.replace(Some(now)) {
        Some(previous) if now.duration_since(previous) <= within => {
            last.set(None);
            true
        }
        _ => false,
    }
}

/// The path a Save As writes to: `destination` itself, with the original picture's extension (or `.png`) when
/// it has none. Only formats the editor can write are accepted.
fn save_as_target(destination: &std::path::Path, original: Option<&std::path::Path>) -> Result<std::path::PathBuf, String> {
    let mut target = destination.to_path_buf();
    if target.extension().is_none() {
        let extension = original
            .and_then(std::path::Path::extension)
            .and_then(|extension| extension.to_str())
            .unwrap_or("png");
        target.set_extension(extension);
    }
    if edit::save_format(&target).is_some() {
        Ok(target)
    } else {
        Err("Save the picture as a PNG, JPEG, WebP, TIFF or BMP file".to_owned())
    }
}

/// The edge of a `width` by `height` area nearest the point `x`, `y`, measured as a share of the area,
/// so a wide area does not favour the top and bottom.
pub fn nearest_side(x: f64, y: f64, width: i32, height: i32) -> gtk::PositionType {
    let (width, height) = (f64::from(width.max(1)), f64::from(height.max(1)));
    let distances = [
        (x / width, gtk::PositionType::Left),
        ((width - x) / width, gtk::PositionType::Right),
        (y / height, gtk::PositionType::Top),
        ((height - y) / height, gtk::PositionType::Bottom),
    ];
    distances.into_iter().min_by(|a, b| a.0.total_cmp(&b.0)).map_or(gtk::PositionType::Bottom, |(_, side)| side)
}

/// The setting value for a side of the viewer.
pub fn side_name(side: gtk::PositionType) -> &'static str {
    match side {
        gtk::PositionType::Top => "top",
        gtk::PositionType::Left => "left",
        gtk::PositionType::Right => "right",
        _ => "bottom",
    }
}

/// The side of the viewer a setting value names.
pub fn side_from_name(name: &str) -> gtk::PositionType {
    match name {
        "top" => gtk::PositionType::Top,
        "left" => gtk::PositionType::Left,
        "right" => gtk::PositionType::Right,
        _ => gtk::PositionType::Bottom,
    }
}

/// The index of the item before or after `index` in a list of `len` items, if there is one.
pub fn neighbour(index: usize, len: usize, forward: bool) -> Option<usize> {
    if forward { (index + 1 < len).then_some(index + 1) } else { index.checked_sub(1) }
}

/// What stepping past the first or last item does.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FolderEnd {
    #[default]
    Stop,
    Loop,
    NextFolder,
}

impl FolderEnd {
    /// The behaviour a setting value names, or the default for any other.
    pub fn from_name(name: &str) -> Self {
        match name {
            "loop" => Self::Loop,
            "next-folder" => Self::NextFolder,
            _ => Self::Stop,
        }
    }
}

/// Every index below `len` but `skip`, in a random order. `below` gives a random number below its argument.
fn shuffled_others(len: usize, skip: usize, mut below: impl FnMut(usize) -> usize) -> Vec<usize> {
    let mut order: Vec<usize> = (0..len).filter(|&index| index != skip).collect();
    // Fisher-Yates: each place takes one of the items not yet placed.
    for place in (1..order.len()).rev() {
        order.swap(place, below(place + 1));
    }
    order
}

/// The item a step moves to in the folder: its neighbour or, when looping, the item at the other end.
fn step_index(index: usize, len: usize, forward: bool, end: FolderEnd) -> Option<usize> {
    neighbour(index, len, forward).or_else(|| (end == FolderEnd::Loop && len > 1).then(|| if forward { 0 } else { len - 1 }))
}

mod imp {
    use super::*;

    #[derive(Default, gtk::CompositeTemplate)]
    #[template(resource = "/au/topher/rsimgv/ui/media_viewer.ui")]
    pub struct MediaViewer {
        #[template_child]
        pub pages: TemplateChild<gtk::Stack>,
        #[template_child]
        pub picture: TemplateChild<gtk::Picture>,
        #[template_child]
        pub canvas: TemplateChild<ImageCanvas>,
        #[template_child]
        pub back_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub filename: TemplateChild<gtk::Label>,
        #[template_child]
        pub position: TemplateChild<gtk::Label>,
        #[template_child]
        pub header_dock: TemplateChild<gtk::Box>,
        #[template_child]
        pub body: TemplateChild<gtk::Box>,
        /// The body and the status bar under it, which the playlist sidebar sits beside.
        #[template_child]
        pub content_column: TemplateChild<gtk::Box>,
        #[template_child]
        pub playlist_split: TemplateChild<OverlaySplitView>,
        #[template_child]
        pub pin_button: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        pub fullscreen_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub edit_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub edit_box: TemplateChild<gtk::Box>,
        #[template_child]
        pub edit_rotate_ccw_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub edit_rotate_cw_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub edit_flip_h_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub edit_flip_v_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub edit_crop_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub edit_resize_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub edit_undo_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub edit_redo_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub edit_save_as_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub edit_save_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub crop_toolbar: TemplateChild<gtk::Box>,
        #[template_child]
        pub crop_x: TemplateChild<gtk::SpinButton>,
        #[template_child]
        pub crop_y: TemplateChild<gtk::SpinButton>,
        #[template_child]
        pub crop_w: TemplateChild<gtk::SpinButton>,
        #[template_child]
        pub crop_h: TemplateChild<gtk::SpinButton>,
        #[template_child]
        pub crop_aspect: TemplateChild<gtk::DropDown>,
        #[template_child]
        pub crop_cancel_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub crop_apply_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub zoom_box: TemplateChild<gtk::Box>,
        #[template_child]
        pub zoom_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub header: TemplateChild<gtk::Revealer>,
        #[template_child]
        pub header_bar: TemplateChild<adw::HeaderBar>,
        #[template_child]
        pub controls_revealer: TemplateChild<gtk::Revealer>,
        #[template_child]
        pub controls: TemplateChild<MediaControls>,
        #[template_child]
        pub overlay: TemplateChild<gtk::Overlay>,
        /// The picture over the status bar, beside a thumbnail bar that sits at the left or right.
        pub(super) picture_column: gtk::Box,
        #[template_child]
        pub status_bar: TemplateChild<gtk::Box>,
        #[template_child]
        pub status_counter: TemplateChild<gtk::Label>,
        #[template_child]
        pub status_name: TemplateChild<gtk::Label>,
        #[template_child]
        pub status_resolution: TemplateChild<gtk::Label>,
        #[template_child]
        pub status_expander: TemplateChild<gtk::Box>,
        #[template_child]
        pub status_fps: TemplateChild<gtk::Label>,
        #[template_child]
        pub status_size: TemplateChild<gtk::Label>,
        /// The views and time watched for the item shown, from the viewing history.
        #[template_child]
        pub status_views: TemplateChild<gtk::Label>,
        /// The tags another system knows the item shown by, such as a Stash scene's.
        #[template_child]
        pub status_tags: TemplateChild<gtk::Label>,
        /// The performers another system knows the item shown by, such as a Stash scene's.
        #[template_child]
        pub status_performers: TemplateChild<gtk::Label>,
        /// The thumbnails of the items, floating over an edge of the picture.
        pub(super) thumbnail_bar: ThumbnailBar,
        /// Slides the thumbnail bar in from its edge and out again.
        pub(super) bar_revealer: gtk::Revealer,
        /// Slides the thumbnail bar in and out when it sits beside the picture, rather than floating over it.
        pub(super) bar_dock: gtk::Revealer,
        /// The side of the picture the bar is on (bottom for `None`), and whether it is turned on.
        pub(super) bar_side: Cell<Option<gtk::PositionType>>,
        pub(super) bar_shown: Cell<bool>,
        /// Whether the bar floats over the picture rather than sitting beside it, and whether, floating, it
        /// stays shown rather than only while the pointer is near.
        pub(super) bar_overlay: Cell<bool>,
        pub(super) bar_pinned: Cell<bool>,
        /// Hides the bar again after it was shown briefly on being turned on.
        pub(super) bar_peek: RefCell<Option<glib::SourceId>>,
        /// Hides the bar once the pointer has been away from it for a while.
        pub(super) bar_hide: RefCell<Option<glib::SourceId>>,
        /// The timer that keeps the video controls up for a moment after the video is skipped, to show where it went.
        pub(super) controls_peek: RefCell<Option<glib::SourceId>>,
        /// Where the pointer last was in the viewer, or `None` once it left.
        pub(super) pointer: Cell<Option<(f64, f64)>>,
        /// Stops the copy being made of the video that is about to be shown.
        pub(super) copying: RefCell<Option<gio::Cancellable>>,
        /// The folder's pictures and videos, in display order, and the index of the one shown.
        pub(super) paths: RefCell<Vec<Location>>,
        pub(super) index: Cell<usize>,
        /// Whether the pictures either side of the item shown are decoded ahead of time.
        pub(super) preloading: Cell<bool>,
        /// Pictures decoded ahead of the item shown, with the paths they are of and whether each is an upscaled copy.
        pub(super) prefetched: RefCell<Vec<(Location, Pixels, bool)>>,
        /// Whether pictures are shown as they are in their files, though an upscaled copy of them exists.
        pub(super) prefer_original: Cell<bool>,
        /// Whether the picture shown is an upscaled copy.
        pub(super) upscaled_shown: Cell<bool>,
        /// Whether an upscaled copy is shown beside its original, either side of a divider, for every picture that has one.
        pub(super) comparing: Cell<bool>,
        /// Marks the latest switch to or from an upscaled copy asked for, so a hash still running for an
        /// earlier one is dropped when it lands instead of switching the picture the user has moved on from.
        pub(super) upscale_generation: Cell<u64>,
        /// Stops the hash looking for the copy the latest switch asked for, where one is running.
        pub(super) upscale_cancel: RefCell<Option<gio::Cancellable>>,
        /// The settings kept for the item shown: a picture's zoom and pan, a video's position and speed. They are
        /// saved when it is left.
        pub(super) file_settings: RefCell<Option<FileSettings>>,
        /// The picture's blurred background setting, kept while edit mode hides it.
        pub(super) blurred_background: Cell<bool>,
        /// Whether the picture viewer is in edit mode.
        pub(super) edit_mode: Cell<bool>,
        /// The file drag source on the pages, removed while a crop selection is being dragged.
        pub(super) file_drag: RefCell<Option<gtk::DragSource>>,
        /// Whether the file drag source is attached to the pages.
        pub(super) file_drag_attached: Cell<bool>,
        /// The picture being edited, while edit mode is on.
        pub(super) edit_state: RefCell<Option<EditState>>,
        /// How the picture looked before edit mode, for cancelling.
        pub(super) edit_original: RefCell<Option<EditOriginal>>,
        /// Counts edit sessions and operations, so an answer for an older one is dropped.
        pub(super) edit_generation: Cell<u64>,
        /// Whether an edit operation or save is running.
        pub(super) edit_busy: Cell<bool>,
        /// Set while the crop toolbar updates its fields, so their signals are not taken for edits.
        pub(super) edit_crop_syncing: Cell<bool>,
        /// Whether the playlist sidebar was open when edit mode began.
        pub(super) edit_playlist_was_shown: Cell<bool>,
        /// Where the thumbnail bar was and whether it was shown when edit mode began.
        pub(super) edit_bar_state: Cell<Option<(gtk::PositionType, bool, bool, bool)>>,
        /// The draggable crop editor, while one is up.
        pub(super) crop_editor: RefCell<Option<CropEditor>>,
        /// What the framing was before the crop editor changed it, to put it back.
        pub(super) crop_edit: Cell<Option<CropEdit>>,
        /// The item a crop edit was started on. Applying its crop to any other item would lock the
        /// wrong video's framing, so finishing against a different item just tears the edit down.
        pub(super) crop_edit_path: RefCell<Option<Location>>,
        /// Which of a file's settings are kept, and the volume and mute state the video started with, so a change to them
        /// can be told from the level a video merely inherited.
        pub(super) remember: Cell<Remember>,
        /// The output aspect ratio set for the video shown, as a ratio name, or `None` for its own.
        pub(super) aspect: RefCell<Option<String>>,
        /// How videos played by mpv are framed.
        pub(super) framing: Cell<crate::mpv::Framing>,
        pub(super) audio_at_load: Cell<(f64, bool)>,
        /// Whether the video shown has a volume and mute state of its own, rather than starting at the application
        /// volume, so a change to the application volume leaves it alone and it is kept for the video.
        pub(super) audio_own: Cell<bool>,
        /// The application volume, from 0 to 2 where 1 is full, that videos without a volume of their own start at.
        pub(super) app_volume: Cell<f64>,
        /// The video shown, if the item is one. The viewer owns it, and the controls drive it.
        pub(super) media: RefCell<Option<gtk::MediaStream>>,
        /// Whether the viewer is hidden with its item still loaded, rather than closed.
        pub(super) suspended: Cell<bool>,
        /// Whether the video was playing when the viewer was suspended, so it plays again when it comes back.
        pub(super) resume_playing: Cell<bool>,
        /// Whether the next load ignores the video's saved position and starts it from the beginning, as
        /// `cursor.activate` with the From Beginning choice asks. Taken by `load`.
        pub(super) ignore_saved_position: Cell<bool>,
        /// Whether the load in flight is that from-the-beginning load, set by `load` and read where the
        /// saved position would be applied.
        pub(super) load_from_start: Cell<bool>,
        /// Whether a video starts again when it ends, and whether the next item plays when it ends instead.
        pub(super) repeat: Cell<bool>,
        pub(super) auto_advance: Cell<bool>,
        /// How long a picture stays up, in seconds, before auto-advance moves on from it.
        pub(super) slideshow_delay: Cell<u32>,
        /// The wait before auto-advance moves on from the picture shown.
        pub(super) slideshow_timer: RefCell<Option<glib::SourceId>>,
        /// Whether the slideshow goes through the items in a random order, and the items it has still to show in this pass
        /// through them, so each is shown once before any is shown again.
        pub(super) slideshow_shuffle: Cell<bool>,
        pub(super) shuffle_left: RefCell<Vec<usize>>,
        /// When the wait to move on from the picture shown began.
        pub(super) slideshow_started: Cell<Option<std::time::Instant>>,
        /// What stepping past the first or last item does.
        pub(super) folder_end: Cell<FolderEnd>,
        /// Whether videos are played by libmpv rather than GTK's own media backend.
        pub(super) use_mpv: Cell<bool>,
        /// Extra mpv command line options for the mpv player.
        pub(super) mpv_options: RefCell<String>,
        /// Whether the controls and the title stay shown, rather than hiding until the pointer comes near.
        pub(super) pinned: Cell<bool>,
        /// Whether the window is fullscreen, where the header floats over the picture and hides.
        pub(super) fullscreen: Cell<bool>,
        /// Hides the header once the pointer has been away from it for a while.
        pub(super) header_hide: RefCell<Option<glib::SourceId>>,
        /// Whether an item has been shown since the viewer was opened, so the next video follows another item.
        pub(super) shown_any: Cell<bool>,
        /// Whether the video being loaded waits before it starts, and the wait under way.
        pub(super) delay_video: Cell<bool>,
        /// Whether the next item shown was stepped to, rather than chosen, so a video there waits to start.
        pub(super) delay_next: Cell<bool>,
        /// How long a stepped-to video waits to start, in milliseconds.
        pub(super) video_start_delay: Cell<u64>,
        pub(super) video_start: RefCell<Option<glib::SourceId>>,
        /// Whether the zoom level is shown, and whether the pointer is hidden while it is still.
        pub(super) zoom_indicator: Cell<ZoomIndicator>,
        pub(super) auto_hide_cursor: Cell<bool>,
        /// Hides the pointer once it has been still over the viewer for a while.
        pub(super) cursor_hide: RefCell<Option<glib::SourceId>>,
        /// Whether the status bar under the item is shown.
        pub(super) status_shown: Cell<bool>,
        /// Whether playback times are shown as the time they take at the playback speed.
        pub(super) scale_times: Cell<bool>,
        /// What is counted in the viewing history, and whether its totals are shown.
        pub(super) history: Cell<HistorySettings>,
        /// The viewing history of the item shown, if it has one.
        pub(super) watch_hash: RefCell<Option<String>>,
        /// The views and watched time already recorded for the item shown, before this visit.
        pub(super) watch_stored: Cell<(u64, f64)>,
        /// How much of the item shown has been watched in this visit.
        pub(super) watch_session: Cell<WatchSession>,
        /// The time spent watching each part of the video shown in this visit, as `WatchHistory::record_heat` takes it.
        pub(super) watch_heat: RefCell<crate::storage::watch_history::SessionHeat>,
        /// The time watched at each part of the video shown that the history held before this visit.
        pub(super) watch_heat_stored: RefCell<(f64, Vec<f64>)>,
        /// When the in-app watch timer last added to the session.
        pub(super) watch_last_tick: Cell<Option<std::time::Instant>>,
        /// The in-app timer that counts the time the item shown is watched.
        pub(super) watch_timer: RefCell<Option<glib::SourceId>>,
        /// The views and whole seconds last written to the status bar, so it is not rewritten on every tick.
        pub(super) watch_shown: Cell<(u64, u64, bool, u8)>,
        /// The rating of the item shown, from 1 to 100, from the viewing history.
        pub(super) watch_rating: Cell<Option<u8>>,
        /// What another system knows of the item shown, looked up through its filesystem, if it was asked.
        pub(super) enrichment: RefCell<Option<vfs::Enrichment>>,
        /// The title another system knows the item shown by, from its metadata or its enrichment, for the overlay's `title`.
        pub(super) status_title: RefCell<Option<String>>,
        /// Where the video controls sit, and the drag that is moving them, with the layout and width it started from.
        pub(super) controls_layout: Cell<ControlsLayout>,
        pub(super) controls_drag: Cell<Option<(ControlsDrag, ControlsLayout, f64)>>,
        /// The overlay of elements over the item, made when it is first wanted.
        pub(super) media_overlay: OnceCell<MediaOverlay>,
        /// The page that shows a video: the blurred thumbnail behind, and the video over it.
        pub(super) video_page: OnceCell<gtk::Overlay>,
        pub(super) backdrop: Backdrop,
        /// The band that shows which edge the thumbnail bar would go to if it were dropped, while it is dragged.
        pub(super) drop_indicator: OnceCell<gtk::Box>,
        /// The surface whose scale the video's frames follow, and the handler that watches it.
        pub(super) scale_watch: RefCell<Option<(gdk::Surface, glib::SignalHandlerId)>>,
        /// The timer that keeps the overlay up to date while any element is on.
        pub(super) overlay_tick: RefCell<Option<glib::SourceId>>,
        /// Where the last skip went and when, so the overlay shows that while the video catches up with it.
        pub(super) seek_landing: Cell<Option<(i64, std::time::Instant)>>,
        /// Whether the last skip went forward.
        pub(super) seek_forward: Cell<bool>,
        /// The settings the video shown has from set times on, and the time of the one applied last.
        pub(super) timeline: RefCell<crate::media::timeline::Timeline>,
        pub(super) timeline_applied: Cell<Option<i64>>,
        /// When the video was last skipped through, for the elements that show for a while after a skip.
        pub(super) changed_at: Cell<[Option<std::time::Instant>; TRIGGERS]>,
        /// What each change an element waits for last read, to tell when it changes, and until when a picture's zoom is
        /// still settling after it is shown.
        pub(super) watched: Cell<[Option<f64>; TRIGGERS]>,
        pub(super) zoom_settles: Cell<Option<std::time::Instant>>,
        pub(super) zoom_scale: Cell<f64>,
        /// The SVP frame interpolation settings, applied to the videos mpv plays.
        pub(super) svp: RefCell<Option<crate::mpv::svp::Config>>,
        /// The filter that applies SVP to the video shown, while SVP is on for it.
        pub(super) svp_filter: RefCell<Option<String>>,
        /// What the notification says once that filter is in place.
        pub(super) svp_announcement: RefCell<Option<String>>,
        /// The timer that puts that filter in place.
        pub(super) svp_timer: RefCell<Option<glib::SourceId>>,
        /// Whether that filter is being kept out, as the video was skipped through or has only just started.
        pub(super) svp_held: Cell<bool>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for MediaViewer {
        const NAME: &'static str = "RsimgvMediaViewer";
        type Type = super::MediaViewer;
        type ParentType = gtk::Box;

        fn class_init(klass: &mut Self::Class) {
            // The template references the controls, so their type must be registered first.
            MediaControls::static_type();
            ImageCanvas::static_type();
            klass.bind_template();
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for MediaViewer {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            let weak = obj.downgrade();
            self.video_start_delay.set(DEFAULT_VIDEO_START_DELAY);
            self.app_volume.set(1.0);
            // A video is shown over a blurred copy of its thumbnail, which fills the view until its frames are up.
            let video_page = gtk::Overlay::new();
            video_page.set_hexpand(true);
            video_page.set_vexpand(true);
            self.backdrop.set_hexpand(true);
            self.backdrop.set_vexpand(true);
            video_page.set_child(Some(&self.backdrop));
            self.pages.remove(&*self.picture);
            video_page.add_overlay(&*self.picture);
            self.pages.add_child(&video_page);
            let _ = self.video_page.set(video_page);
            // Frames follow the scale of the surface the picture is on, which changes when the window moves between displays.
            self.picture.connect_map({
                let weak = weak.clone();
                move |_| {
                    if let Some(viewer) = weak.upgrade() {
                        viewer.watch_display_scale();
                    }
                }
            });
            obj.setup_controls_placement();
            // The overlay is kept up to date only while the viewer is on screen.
            obj.connect_map(|viewer| {
                viewer.sync_overlay_tick();
                viewer.refresh_overlay();
            });
            obj.connect_unmap(|viewer| viewer.sync_overlay_tick());
            let weak_viewer = obj.downgrade();
            let preview_watch = crate::ui::media_overlay::watch_preview(weak_viewer.clone(), move || {
                if let Some(viewer) = weak_viewer.upgrade() {
                    viewer.sync_overlay_tick();
                    viewer.refresh_overlay();
                }
            });
            // The watch ends with the viewer, so the overlay's list holds no dead entry for it.
            obj.connect_destroy(move |_| crate::ui::media_overlay::unwatch_preview(preview_watch));

            // The picture sits in a column of its own, so a thumbnail bar beside it can run the full height with the
            // status bar under the picture alone.
            self.picture_column.set_orientation(gtk::Orientation::Vertical);
            self.picture_column.set_hexpand(true);
            self.picture_column.set_vexpand(true);
            self.body.remove(&*self.overlay);
            self.picture_column.append(&*self.overlay);
            self.body.append(&self.picture_column);

            // Dragging the shown file carries it to other applications. A zoomed picture is panned by dragging
            // instead, and a crop selection is dragged to resize it, so there is no file drag then.
            let drag = gtk::DragSource::new();
            drag.set_actions(gtk::gdk::DragAction::COPY);
            drag.connect_prepare({
                let weak = weak.clone();
                move |_, _, _| {
                    let viewer = weak.upgrade()?;
                    let imp = viewer.imp();
                    let shows_canvas = imp.pages.visible_child().as_ref() == Some(imp.canvas.upcast_ref::<gtk::Widget>());
                    if shows_canvas && (imp.canvas.is_zoomed() || imp.canvas.is_cropping()) {
                        return None;
                    }
                    Some(drag::file_list(&[viewer.shown_path()?]))
                }
            });
            self.pages.add_controller(drag.clone());
            self.file_drag.replace(Some(drag));
            self.file_drag_attached.set(true);

            // A file dropped on the viewer is shown, wherever it is.
            let drop = gtk::DropTarget::new(gtk::gdk::FileList::static_type(), gtk::gdk::DragAction::COPY);
            drop.connect_drop({
                let weak = weak.clone();
                move |_, value, _, _| {
                    let Some(viewer) = weak.upgrade() else { return false };
                    if viewer.is_cropping_image() {
                        return false;
                    }
                    let Some(path) = drag::dropped_paths(value).into_iter().find(|path| crate::fs::known_dir(path) != Some(true)) else { return false };
                    viewer.emit_by_name::<()>("file-dropped", &[&path.to_stored()]);
                    true
                }
            });
            obj.add_controller(drop);

            self.back_button.connect_clicked({
                let weak = weak.clone();
                move |_| {
                    if let Some(viewer) = weak.upgrade() {
                        viewer.request_back();
                    }
                }
            });
            self.controls.connect_audio_adjusted({
                let weak = weak.clone();
                move |_| {
                    if let Some(viewer) = weak.upgrade() {
                        // The video now has a level of its own, which a change to the application volume leaves be.
                        viewer.imp().audio_own.set(true);
                    }
                }
            });
            self.controls.connect_auto_advance_requested({
                let weak = weak.clone();
                move |_| {
                    if let Some(viewer) = weak.upgrade() {
                        viewer.toggle_auto_advance();
                    }
                }
            });
            self.controls.connect_favourite_requested({
                let weak = weak.clone();
                move |_| {
                    if let Some(viewer) = weak.upgrade() {
                        viewer.toggle_favourite();
                    }
                }
            });
            self.controls.connect_previous_requested({
                let weak = weak.clone();
                move |_| {
                    if let Some(viewer) = weak.upgrade() {
                        viewer.step(false);
                    }
                }
            });
            self.controls.connect_next_requested({
                let weak = weak.clone();
                move |_| {
                    if let Some(viewer) = weak.upgrade() {
                        viewer.step(true);
                    }
                }
            });

            let motion = gtk::EventControllerMotion::new();
            motion.set_propagation_phase(gtk::PropagationPhase::Capture);
            motion.connect_motion({
                let weak = weak.clone();
                move |_, x, y| {
                    if let Some(viewer) = weak.upgrade() {
                        viewer.wake_cursor();
                        viewer.reveal_near(Some((x, y)));
                    }
                }
            });
            motion.connect_leave({
                let weak = weak.clone();
                move |_| {
                    if let Some(viewer) = weak.upgrade() {
                        viewer.reveal_near(None);
                    }
                }
            });
            obj.add_controller(motion);

            // The overlay's elements are added to the overlay first, so the thumbnail bar and the drop indicator, added
            // after, lie over them.
            obj.media_overlay();
            self.bar_revealer.set_transition_duration(BAR_SLIDE_MS);
            self.bar_dock.set_transition_duration(BAR_SLIDE_MS);
            self.overlay.add_overlay(&self.bar_revealer);
            self.pin_button.connect_toggled({
                let weak = weak.clone();
                move |button| {
                    let Some(viewer) = weak.upgrade() else { return };
                    viewer.imp().pinned.set(button.is_active());
                    viewer.place_header();
                    viewer.reveal_near(viewer.imp().pointer.get());
                }
            });
            self.canvas.connect_scale_changed({
                let weak = weak.clone();
                move |_, scale| {
                    if let Some(viewer) = weak.upgrade() {
                        viewer.imp().zoom_scale.set(scale);
                        viewer.imp().zoom_label.set_label(&format!("{:.0}%", scale * 100.0));
                        viewer.update_zoom_indicator();
                    }
                }
            });
            let indicator = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            indicator.add_css_class("thumbnail-drop-indicator");
            indicator.set_can_target(false);
            indicator.set_visible(false);
            self.overlay.add_overlay(&indicator);
            let _ = self.drop_indicator.set(indicator);
            self.thumbnail_bar.connect_side_hovered({
                let weak = weak.clone();
                move |bar, x, y| {
                    let Some(viewer) = weak.upgrade() else { return };
                    let Some(point) = bar.compute_point(&viewer, &gtk::graphene::Point::new(x as f32, y as f32)) else { return };
                    let side = nearest_side(f64::from(point.x()), f64::from(point.y()), viewer.width(), viewer.height());
                    viewer.show_drop_indicator(Some(side));
                }
            });
            self.thumbnail_bar.connect_side_hover_ended({
                let weak = weak.clone();
                move |_| {
                    if let Some(viewer) = weak.upgrade() {
                        viewer.show_drop_indicator(None);
                    }
                }
            });
            self.thumbnail_bar.connect_side_dropped({
                let weak = weak.clone();
                move |bar, x, y| {
                    let Some(viewer) = weak.upgrade() else { return };
                    let Some(point) = bar.compute_point(&viewer, &gtk::graphene::Point::new(x as f32, y as f32)) else {
                        return;
                    };
                    let side = nearest_side(f64::from(point.x()), f64::from(point.y()), viewer.width(), viewer.height());
                    viewer.emit_by_name::<()>("thumbnail-side-requested", &[&side_name(side)]);
                }
            });
            self.thumbnail_bar.connect_size_chosen({
                let weak = weak.clone();
                move |_, size| {
                    if let Some(viewer) = weak.upgrade() {
                        viewer.emit_by_name::<()>("thumbnail-size-requested", &[&size]);
                    }
                }
            });
            self.thumbnail_bar.connect_item_activated({
                let weak = weak.clone();
                move |_, index| {
                    if let Some(viewer) = weak.upgrade() {
                        viewer.load(index);
                    }
                }
            });
            // Image edit mode: the crop toolbar, its fields, and the header's editing buttons.
            self.crop_aspect.set_model(Some(&gtk::StringList::new(edit::ASPECT_LABELS)));
            self.crop_aspect.set_selected(0);
            let crop_spins = [
                ((*self.crop_x).clone(), CropField::X),
                ((*self.crop_y).clone(), CropField::Y),
                ((*self.crop_w).clone(), CropField::Width),
                ((*self.crop_h).clone(), CropField::Height),
            ];
            for (spin, field) in crop_spins {
                spin.connect_value_changed({
                    let weak = weak.clone();
                    move |_| {
                        if let Some(viewer) = weak.upgrade() {
                            viewer.crop_field_changed(field);
                        }
                    }
                });
            }
            self.crop_aspect.connect_selected_notify({
                let weak = weak.clone();
                move |_| {
                    if let Some(viewer) = weak.upgrade() {
                        viewer.crop_aspect_changed();
                    }
                }
            });
            self.canvas.connect_crop_changed({
                let weak = weak.clone();
                move |_| {
                    if let Some(viewer) = weak.upgrade() {
                        viewer.sync_crop_fields();
                    }
                }
            });
            self.crop_apply_button.connect_clicked({
                let weak = weak.clone();
                move |_| {
                    if let Some(viewer) = weak.upgrade() {
                        viewer.apply_edit_crop();
                    }
                }
            });
            self.crop_cancel_button.connect_clicked({
                let weak = weak.clone();
                move |_| {
                    if let Some(viewer) = weak.upgrade() {
                        viewer.cancel_edit_crop();
                    }
                }
            });
            let crop_keys = gtk::EventControllerKey::new();
            crop_keys.set_propagation_phase(gtk::PropagationPhase::Capture);
            crop_keys.connect_key_pressed({
                let weak = weak.clone();
                move |_, key, _, _| match key {
                    gdk::Key::Escape => {
                        if let Some(viewer) = weak.upgrade() {
                            viewer.cancel_edit_crop();
                        }
                        glib::Propagation::Stop
                    }
                    gdk::Key::Return | gdk::Key::KP_Enter => {
                        if let Some(viewer) = weak.upgrade() {
                            viewer.apply_edit_crop();
                        }
                        glib::Propagation::Stop
                    }
                    _ => glib::Propagation::Proceed,
                }
            });
            self.crop_toolbar.add_controller(crop_keys);
            self.edit_button.connect_clicked({
                let weak = weak.clone();
                move |_| {
                    if let Some(viewer) = weak.upgrade() {
                        viewer.begin_image_edit();
                    }
                }
            });
            self.edit_rotate_ccw_button.connect_clicked({
                let weak = weak.clone();
                move |_| {
                    if let Some(viewer) = weak.upgrade() {
                        viewer.edit_rotate(false);
                    }
                }
            });
            self.edit_rotate_cw_button.connect_clicked({
                let weak = weak.clone();
                move |_| {
                    if let Some(viewer) = weak.upgrade() {
                        viewer.edit_rotate(true);
                    }
                }
            });
            self.edit_flip_h_button.connect_clicked({
                let weak = weak.clone();
                move |_| {
                    if let Some(viewer) = weak.upgrade() {
                        viewer.edit_flip(true);
                    }
                }
            });
            self.edit_flip_v_button.connect_clicked({
                let weak = weak.clone();
                move |_| {
                    if let Some(viewer) = weak.upgrade() {
                        viewer.edit_flip(false);
                    }
                }
            });
            self.edit_crop_button.connect_clicked({
                let weak = weak.clone();
                move |_| {
                    if let Some(viewer) = weak.upgrade() {
                        if viewer.imp().canvas.is_cropping() {
                            viewer.cancel_edit_crop();
                        } else {
                            viewer.start_edit_crop();
                        }
                    }
                }
            });
            self.edit_resize_button.connect_clicked({
                let weak = weak.clone();
                move |_| {
                    if let Some(viewer) = weak.upgrade() {
                        viewer.open_resize_dialog();
                    }
                }
            });
            self.edit_undo_button.connect_clicked({
                let weak = weak.clone();
                move |_| {
                    if let Some(viewer) = weak.upgrade() {
                        viewer.edit_undo();
                    }
                }
            });
            self.edit_redo_button.connect_clicked({
                let weak = weak.clone();
                move |_| {
                    if let Some(viewer) = weak.upgrade() {
                        viewer.edit_redo();
                    }
                }
            });
            let save_as_clicks = Rc::new(Cell::new(None));
            self.edit_save_as_button.connect_clicked({
                let weak = weak.clone();
                let clicks = save_as_clicks.clone();
                move |_| {
                    if let Some(viewer) = weak.upgrade() {
                        if is_double_click(&clicks) {
                            viewer.save_image_edit_as();
                        }
                    }
                }
            });
            let save_clicks = Rc::new(Cell::new(None));
            self.edit_save_button.connect_clicked({
                let weak = weak.clone();
                let clicks = save_clicks.clone();
                move |_| {
                    if let Some(viewer) = weak.upgrade() {
                        if is_double_click(&clicks) {
                            viewer.save_image_edit();
                        }
                    }
                }
            });
            obj.set_thumbnail_bar(gtk::PositionType::Bottom, false, true, false);

        }

        fn signals() -> &'static [Signal] {
            use std::sync::LazyLock;
            static SIGNALS: LazyLock<Vec<Signal>> =
                LazyLock::new(|| vec![Signal::builder("back-requested").build(), Signal::builder("favourite-changed").build(), Signal::builder("item-changed").param_types([String::static_type()]).build(), Signal::builder("file-dropped").param_types([String::static_type()]).build(), Signal::builder("thumbnail-side-requested").param_types([String::static_type()]).build(), Signal::builder("thumbnail-size-requested").param_types([i32::static_type()]).build(), Signal::builder("folder-end-reached").param_types([bool::static_type()]).build(), Signal::builder("notification-requested").param_types([String::static_type(), bool::static_type()]).build(), Signal::builder("controls-layout-changed").param_types([f64::static_type(), f64::static_type(), f64::static_type()]).build()]);
            SIGNALS.as_ref()
        }
    }

    impl WidgetImpl for MediaViewer {}
    impl BoxImpl for MediaViewer {}
}

glib::wrapper! {
    pub struct MediaViewer(ObjectSubclass<imp::MediaViewer>)
        @extends gtk::Box, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget, gtk::Orientable;
}

/// The captures `MediaViewer::screenshots_at` is working through on its temporary stream: the positions
/// asked for, in microseconds from the video's start, and the frames captured at them so far, each with
/// the position its frame is at. `generation` counts the captures asked for, so a reply that comes in
/// after its capture timed out finds a different count and is let go.
struct TimestampCaptures {
    stream: Option<crate::mpv::MpvStream>,
    timestamps: Vec<i64>,
    index: usize,
    results: Vec<Option<(gdk::Texture, Option<i64>)>>,
    generation: u64,
    started: bool,
    finished: bool,
    asked_at: std::time::Instant,
    timer: Option<glib::SourceId>,
    poll_timer: Option<glib::SourceId>,
}

impl TimestampCaptures {
    fn take_timer(&mut self) {
        if let Some(timer) = self.timer.take() {
            timer.remove();
        }
    }
}

/// Records `capture` for the timestamp in flight and goes on to the next, or ends the captures when there
/// are none left.
fn timestamp_record(state: &Rc<RefCell<TimestampCaptures>>, loop_: &glib::MainLoop, capture: Option<(gdk::Texture, Option<i64>)>) {
    {
        let mut state = state.borrow_mut();
        if state.finished {
            return;
        }
        state.take_timer();
        state.results.push(capture);
        state.index += 1;
        state.generation += 1;
    }
    timestamp_next(state, loop_);
}

/// Asks the temporary stream for the next timestamp's frame, once it has loaded its file: it seeks there
/// (on its own player, so the video in the viewer is not disturbed) and captures the frame the seek lands
/// on, held until the seek lands as `screenshot_async` holds captures asked for mid-seek. A capture the
/// player does not answer within TIMESTAMP_STEP_WAIT is recorded as missing and the next timestamp follows.
fn timestamp_next(state: &Rc<RefCell<TimestampCaptures>>, loop_: &glib::MainLoop) {
    let (stream, target, generation) = {
        let mut state = state.borrow_mut();
        if state.finished {
            return;
        }
        let Some(stream) = state.stream.clone() else { return };
        if !state.started {
            if !stream.is_prepared() {
                return;
            }
            state.started = true;
        }
        if state.index >= state.timestamps.len() {
            drop(state);
            loop_.quit();
            return;
        }
        state.take_timer();
        state.generation += 1;
        (stream, state.timestamps[state.index], state.generation)
    };
    let (timer_state, timer_loop) = (Rc::downgrade(state), loop_.clone());
    let timer = glib::timeout_add_local_once(TIMESTAMP_STEP_WAIT, move || {
        if let Some(state) = timer_state.upgrade() {
            if state.borrow().generation == generation {
                // This timer is firing, so its id is let go rather than removed: removing a source that
                // is already gone panics in glib.
                state.borrow_mut().timer.take();
                timestamp_record(&state, &timer_loop, None);
            }
        }
    });
    state.borrow_mut().timer = Some(timer);
    stream.upcast_ref::<gtk::MediaStream>().seek(target);
    let (answer_state, answer_loop) = (state.clone(), loop_.clone());
    let answer_stream = stream.clone();
    stream.screenshot_async(move |texture| {
        if answer_state.borrow().generation != generation {
            return;
        }
        let actual = texture.as_ref().map(|_| answer_stream.timestamp());
        timestamp_record(&answer_state, &answer_loop, texture.map(|frame| (frame, actual)));
    });
}

impl MediaViewer {
    /// The split view around the picture, whose sidebar holds the playlist while the viewer is shown.
    pub fn playlist_split(&self) -> OverlaySplitView {
        self.imp().playlist_split.clone()
    }

    /// The overlay over the picture, which the keybindings list sits over while the viewer is open.
    pub fn overlay(&self) -> gtk::Overlay {
        (*self.imp().overlay).clone()
    }

    /// Shows the item at `index` of `paths`, the folder's pictures and videos in display order.
    pub fn show(&self, paths: Vec<Location>, index: usize) {
        let imp = self.imp();
        imp.suspended.set(false);
        imp.resume_playing.set(false);
        imp.thumbnail_bar.set_paths(&paths);
        imp.paths.replace(paths);
        imp.shuffle_left.take();
        imp.prefetched.borrow_mut().clear();
        self.load(index);
    }

    /// Puts the thumbnail bar on the `side` of the picture, turned on or off. Floating (`overlay`), it lies over
    /// the picture and slides in only while the pointer is near that edge, unless `pinned`. A pinned bar never floats:
    /// it sits beside the picture, so the overlay over the picture keeps to the picture's own area. Turning it on or
    /// off slides it, as the settings say.
    pub fn set_thumbnail_bar(&self, side: gtk::PositionType, shown: bool, overlay: bool, pinned: bool) {
        let imp = self.imp();
        let turned_on = shown && !imp.bar_shown.get();
        let floating = overlay && !pinned;
        // A change of only whether the bar is shown, on the same side and in the same mode, slides the bar already in
        // place rather than taking it out and putting it back, which would show it at once.
        let in_place = imp.bar_side.get() == Some(side) && imp.bar_overlay.get() == floating;
        imp.bar_side.set(Some(side));
        imp.bar_shown.set(shown);
        imp.bar_overlay.set(floating);
        imp.bar_pinned.set(pinned);
        self.place_status_bar();
        let bar = &imp.thumbnail_bar;
        let revealer = &imp.bar_revealer;
        let dock = &imp.bar_dock;
        bar.set_side(side);
        bar.set_toggles(pinned, overlay);

        if in_place && bar.parent().is_some() {
            if floating {
                if turned_on && !pinned {
                    self.peek_thumbnail_bar();
                } else {
                    self.reveal_near(imp.pointer.get());
                }
            } else {
                dock.set_reveal_child(shown);
            }
            return;
        }

        // Take the bar out of wherever it is, then put it where it now goes.
        let body = &*imp.body;
        if bar.parent().as_ref() == Some(body.upcast_ref::<gtk::Widget>()) {
            body.remove(bar);
        }
        if dock.parent().as_ref() == Some(body.upcast_ref::<gtk::Widget>()) {
            body.remove(dock);
        }
        if dock.child().is_some() {
            dock.set_child(None::<&gtk::Widget>);
        }
        if revealer.child().is_some() {
            revealer.set_child(None::<&gtk::Widget>);
        }
        revealer.set_visible(false);
        bar.set_visible(true);

        if !floating {
            // The viewer box runs across the bar: a column with the bar above or below, a row beside.
            let horizontal = matches!(side, gtk::PositionType::Top | gtk::PositionType::Bottom);
            body.set_orientation(if horizontal { gtk::Orientation::Vertical } else { gtk::Orientation::Horizontal });
            dock.set_transition_type(match side {
                gtk::PositionType::Top => gtk::RevealerTransitionType::SlideDown,
                gtk::PositionType::Bottom => gtk::RevealerTransitionType::SlideUp,
                gtk::PositionType::Left => gtk::RevealerTransitionType::SlideRight,
                _ => gtk::RevealerTransitionType::SlideLeft,
            });
            dock.set_child(Some(bar));
            dock.set_visible(true);
            dock.set_reveal_child(shown);
            if matches!(side, gtk::PositionType::Top | gtk::PositionType::Left) {
                body.prepend(dock);
            } else {
                body.append(dock);
            }
            return;
        }

        let (halign, valign, transition) = match side {
            gtk::PositionType::Top => (gtk::Align::Fill, gtk::Align::Start, gtk::RevealerTransitionType::SlideDown),
            gtk::PositionType::Bottom => (gtk::Align::Fill, gtk::Align::End, gtk::RevealerTransitionType::SlideUp),
            gtk::PositionType::Left => (gtk::Align::Start, gtk::Align::Fill, gtk::RevealerTransitionType::SlideRight),
            _ => (gtk::Align::End, gtk::Align::Fill, gtk::RevealerTransitionType::SlideLeft),
        };
        revealer.set_halign(halign);
        revealer.set_valign(valign);
        revealer.set_transition_type(transition);
        revealer.set_child(Some(bar));
        revealer.set_visible(true);
        if turned_on && !pinned {
            self.peek_thumbnail_bar();
        } else {
            self.reveal_near(imp.pointer.get());
        }
    }

    /// The thumbnail bar, so its toggles can be followed.
    pub fn thumbnail_bar(&self) -> &ThumbnailBar {
        &self.imp().thumbnail_bar
    }

    /// Sets whether the pictures either side of the item shown are decoded ahead of time. Those already decoded are
    /// let go when it is turned off; when it is turned on, it starts with the next item shown.
    pub fn set_preloading(&self, preloading: bool) {
        let imp = self.imp();
        imp.preloading.set(preloading);
        if !preloading {
            imp.prefetched.borrow_mut().clear();
        }
    }

    /// Makes the thumbnails `size` pixels.
    pub fn set_thumbnail_size(&self, size: i32) {
        self.imp().thumbnail_bar.set_thumbnail_size(size);
    }

    /// Shows `display` under each thumbnail in the thumbnail bar: nothing, the file name, or its title.
    pub fn set_thumbnail_label_display(&self, display: LabelDisplay) {
        self.imp().thumbnail_bar.set_names(display);
    }

    /// Shows the thumbnail bar for a moment, then leaves it to the pointer.
    fn peek_thumbnail_bar(&self) {
        let imp = self.imp();
        if let Some(source) = imp.bar_peek.take() {
            source.remove();
        }
        imp.bar_revealer.set_reveal_child(true);
        let weak = self.downgrade();
        let source = glib::timeout_add_local_once(std::time::Duration::from_millis(BAR_PEEK_MS), move || {
            let Some(viewer) = weak.upgrade() else { return };
            viewer.imp().bar_peek.take();
            viewer.reveal_near(viewer.imp().pointer.get());
        });
        imp.bar_peek.replace(Some(source));
    }

    /// Calls `callback` with the side, as a setting value, that the thumbnail bar was dragged to.
    pub fn connect_thumbnail_side_requested<F: Fn(&Self, &str) + 'static>(&self, callback: F) -> glib::SignalHandlerId {
        self.connect_local("thumbnail-side-requested", false, move |values| {
            let viewer = values[0].get::<MediaViewer>().expect("viewer argument");
            let side = values[1].get::<String>().expect("side argument");
            callback(&viewer, &side);
            None
        })
    }

    /// Calls `callback` with the thumbnail size, in pixels, the thumbnail bar was resized to.
    pub fn connect_thumbnail_size_requested<F: Fn(&Self, i32) + 'static>(&self, callback: F) -> glib::SignalHandlerId {
        self.connect_local("thumbnail-size-requested", false, move |values| {
            let viewer = values[0].get::<MediaViewer>().expect("viewer argument");
            let size = values[1].get::<i32>().expect("size argument");
            callback(&viewer, size);
            None
        })
    }

    /// Calls `callback` with the direction of a step past the end of the folder, when that goes on to the next folder.
    pub fn connect_folder_end_reached<F: Fn(&Self, bool) + 'static>(&self, callback: F) -> glib::SignalHandlerId {
        self.connect_local("folder-end-reached", false, move |values| {
            let viewer = values[0].get::<MediaViewer>().expect("viewer argument");
            let forward = values[1].get::<bool>().expect("direction argument");
            callback(&viewer, forward);
            None
        })
    }

    /// Sets what stepping past the first or last item does.
    pub fn set_folder_end(&self, end: FolderEnd) {
        let imp = self.imp();
        imp.folder_end.set(end);
        self.update_navigation(imp.index.get(), imp.paths.borrow().len());
    }

    /// Enables the previous and next controls for the steps that can be taken from the item at `index`.
    fn update_navigation(&self, index: usize, len: usize) {
        let end = self.imp().folder_end.get();
        let can_step = |forward| end == FolderEnd::NextFolder || step_index(index, len, forward, end).is_some();
        self.imp().controls.set_navigation(can_step(false), can_step(true));
    }

    /// Replaces the items with `paths`, as the folder they come from has changed. The item shown stays shown, at
    /// its new place; if it is gone, the item at its place takes its place instead.
    pub fn update_paths(&self, paths: Vec<Location>) {
        let imp = self.imp();
        let len = paths.len();
        let old_index = imp.index.get();
        let current = imp.paths.borrow().get(old_index).cloned();
        let found = current.as_ref().and_then(|current| paths.iter().position(|path| path == current));
        // The shown item is gone (or the list emptied): release it while `imp.paths` and the file
        // settings still describe it, so its watch session finishes against the old item and its
        // video stops, instead of the release inside the next load attributing them to a successor.
        if found.is_none() && current.is_some() {
            self.release();
        }
        imp.thumbnail_bar.set_paths(&paths);
        imp.paths.replace(paths);
        // The places of the items have changed, so the pass through them starts over.
        imp.shuffle_left.take();
        match found {
            Some(index) => {
                imp.index.set(index);
                imp.thumbnail_bar.select(index);
                imp.position.set_label(&format!("{} / {}", index + 1, len));
                self.update_navigation(index, len);
                self.refresh_status();
            }
            None if len > 0 => self.load(old_index.min(len - 1)),
            None => {
                // Nothing is shown any more: `release` already cleared the media, so clear the
                // labels that named the removed item too.
                imp.index.set(0);
                imp.filename.set_label("");
                imp.position.set_label("");
                self.update_navigation(0, 0);
            }
        }
    }

    /// Stops any video and drops the items, so the viewer holds nothing once it is hidden.
    pub fn close(&self) {
        // Closing the viewer ends the slideshow, so opening it again shows a picture that stays.
        if self.imp().auto_advance.replace(false) {
            self.imp().controls.set_auto_advance(false);
        }
        self.imp().suspended.set(false);
        self.imp().resume_playing.set(false);
        self.release();
        self.imp().shown_any.set(false);
        self.imp().paths.take();
    }

    /// Calls `callback` with the path of a file dropped on the viewer.
    pub fn connect_file_dropped<F: Fn(&Self, &Location) + 'static>(&self, callback: F) -> glib::SignalHandlerId {
        self.connect_local("file-dropped", false, move |values| {
            let viewer = values[0].get::<MediaViewer>().expect("viewer argument");
            let path = values[1].get::<String>().expect("path argument");
            callback(&viewer, &Location::from_stored(&path));
            None
        })
    }

    /// Calls `callback` when the viewer asks to go back, by its Back button or Escape.
    pub fn connect_back_requested<F: Fn(&Self) + 'static>(&self, callback: F) -> glib::SignalHandlerId {
        self.connect_local("back-requested", false, move |values| {
            let viewer = values[0].get::<MediaViewer>().expect("viewer argument");
            callback(&viewer);
            None
        })
    }

    /// Sets how long, in milliseconds, a video waits to start after stepping to it. Choosing a video starts it at once.
    pub fn set_video_start_delay(&self, millis: i32) {
        self.imp().video_start_delay.set(millis.max(0) as u64);
    }

    /// Has the next item shown count as stepped to, so a video there waits to start.
    pub fn delay_next_video(&self) {
        self.imp().delay_next.set(true);
    }

    /// Shows the item at `index` of the items it has, if there is one.
    pub fn go_to(&self, index: usize) {
        self.load(index);
    }

    /// Shows the first item, or the last if `last` is set.
    pub fn jump(&self, last: bool) {
        let imp = self.imp();
        let len = imp.paths.borrow().len();
        if len > 0 {
            self.load(if last { len - 1 } else { 0 });
        }
    }

    /// Whether a manual crop is being edited over the video.
    pub fn is_crop_editing(&self) -> bool {
        self.imp().crop_editor.borrow().is_some()
    }

    /// Opens a draggable crop over the video, or closes the one that is open. The video is shown uncropped while it is
    /// being edited, and the crop is applied and kept with the file when Apply is pressed.
    pub fn toggle_manual_crop(&self) {
        if self.imp().crop_editor.borrow().is_some() {
            self.finish_crop_edit(None);
            return;
        }
        let imp = self.imp();
        let stream = imp.media.borrow().as_ref().and_then(|media| media.downcast_ref::<crate::mpv::MpvStream>()).cloned();
        let Some(stream) = stream else {
            self.announce("Manual cropping needs a video played by mpv", true);
            return;
        };
        let Some(source) = stream.source_size() else {
            self.announce("The video's size is not known yet", true);
            return;
        };
        let initial = stream.crop().map(|rect| CropFraction::from_rect(rect, source)).unwrap_or_else(CropFraction::full);
        imp.crop_edit.set(Some(CropEdit { framing: imp.framing.get(), locked: stream.crop_locked(), crop: stream.crop(), zoom: stream.zoom() }));
        imp.crop_edit_path.replace(self.shown_path());
        stream.set_zoom(Default::default());
        self.pause();
        stream.begin_uncrop_preview();
        stream.unlock_crop();
        stream.set_framing(Framing { crop: None, trim_pixels: 0, aspect: None, backdrop: None });
        stream.lock_crop(None);

        let weak = self.downgrade();
        let apply_weak = weak.clone();
        let cancel_weak = weak.clone();
        let editor = CropEditor::new(
            source,
            initial,
            move |crop| {
                if let Some(viewer) = apply_weak.upgrade() {
                    let weak = viewer.downgrade();
                    glib::idle_add_local_once(move || {
                        if let Some(viewer) = weak.upgrade() {
                            viewer.finish_crop_edit(Some(crop));
                        }
                    });
                }
            },
            {
                let (viewer, stream) = (weak.clone(), stream.clone());
                move |done| {
                    let viewer = viewer.clone();
                    stream.detect_crop(move |found| {
                        if found.is_none() {
                            if let Some(viewer) = viewer.upgrade() {
                                viewer.announce("No crop found", true);
                            }
                        }
                        done(found);
                    });
                }
            },
            move || {
                if let Some(viewer) = cancel_weak.upgrade() {
                    let weak = viewer.downgrade();
                    glib::idle_add_local_once(move || {
                        if let Some(viewer) = weak.upgrade() {
                            viewer.finish_crop_edit(None);
                        }
                    });
                }
            },
        );
        imp.overlay.add_overlay(&editor.root);
        editor.root.grab_focus();
        imp.crop_editor.replace(Some(editor));
        self.announce("Drag the crop, then Apply", false);
    }

    /// Puts the framing back after a crop edit, applying and keeping `crop` when one is given, or the crop that was
    /// there before when it is not.
    fn finish_crop_edit(&self, crop: Option<CropFraction>) {
        let imp = self.imp();
        let Some(editor) = imp.crop_editor.take() else { return };
        let edit_path = imp.crop_edit_path.take();
        imp.overlay.remove_overlay(&editor.root);
        let Some(state) = imp.crop_edit.take() else { return };
        // The item changed under the edit (a load won the race to `release`, or navigation slipped
        // past the key guard): the editor is already torn down above, and restoring framing or
        // locking a crop now would land on the wrong video. Just stop here.
        if edit_path.is_some() && self.shown_path() != edit_path {
            return;
        }
        let stream = imp.media.borrow().as_ref().and_then(|media| media.downcast_ref::<crate::mpv::MpvStream>()).cloned();
        let Some(stream) = stream else { return };
        stream.unlock_crop();
        stream.set_framing(state.framing);
        stream.set_zoom(state.zoom);
        match crop {
            Some(crop) => {
                let Some(source) = stream.source_size() else { return };
                let rect = crop.to_rect(source);
                stream.begin_crop_preview(rect);
                stream.lock_crop(Some(rect));
                // A dragged crop is exact, so the standard shape is let go.
                let _ = crate::settings::app_settings().set_string("video.crop.ratio", "auto");
                self.save_crop_lock(Some(rect), true);
                self.announce("Crop set", false);
            }
            None => {
                if state.locked {
                    if let Some(crop) = state.crop {
                        stream.begin_crop_preview(crop);
                    }
                    stream.lock_crop(state.crop);
                }
                self.announce("Crop editing cancelled", false);
            }
        }
    }

    /// Holds the crop the video shown has now, or lets it be detected again. The lock and its rectangle are kept with
    /// the file's settings, so they are there next time it is shown.
    pub fn toggle_crop_lock(&self) {
        let imp = self.imp();
        let stream = imp.media.borrow().as_ref().and_then(|media| media.downcast_ref::<crate::mpv::MpvStream>()).cloned();
        let Some(stream) = stream else {
            self.announce("Crop locking needs a video played by mpv", true);
            return;
        };
        if stream.crop_locked() {
            stream.unlock_crop();
            self.save_crop_lock(None, false);
            self.announce("Crop unlocked", false);
            return;
        }
        let crop = stream.crop();
        stream.lock_crop(crop);
        self.save_crop_lock(crop, true);
        match crop {
            Some(rect) => self.announce(&format!("Crop locked: {} × {}", rect.width, rect.height), false),
            None => self.announce("Crop locked: the whole frame", false),
        }
    }

    /// Saves whether the crop is locked for the file shown, and its rectangle when there is one. `None` as the crop
    /// removes the rectangle, so a locked whole frame is not mistaken for one.
    fn save_crop_lock(&self, crop: Option<crate::mpv::framing::CropRect>, locked: bool) {
        let imp = self.imp();
        let mut settings = imp.file_settings.borrow_mut().take();
        if settings.is_none() {
            settings = self.shown_path().and_then(|path| FileSettings::for_file(&path).ok());
        }
        let Some(current) = settings.as_mut() else {
            eprintln!("rsimgv: could not keep the locked crop: the file's settings cannot be read");
            return;
        };
        let mut changes: Vec<(&str, Option<serde_yaml_ng::Value>)> = vec![("crop-locked", Some(locked.into()))];
        match crop.filter(|_| locked) {
            Some(rect) => {
                changes.extend([
                    (CROP_KEYS[0], Some(i64::from(rect.width).into())),
                    (CROP_KEYS[1], Some(i64::from(rect.height).into())),
                    (CROP_KEYS[2], Some(i64::from(rect.left).into())),
                    (CROP_KEYS[3], Some(i64::from(rect.top).into())),
                ]);
            }
            None if locked => changes.extend(CROP_KEYS.map(|key| (key, None))),
            None => {}
        }
        if let Err(err) = current.apply(changes) {
            eprintln!("rsimgv: could not save the locked crop: {err}");
        }
        imp.file_settings.replace(settings);
        if let Some(path) = self.shown_path() {
            if let Some(crops) = VideoCrops::shared() {
                if let Err(err) = crops.set(&path, crop.filter(|_| locked)) {
                    eprintln!("rsimgv: could not keep the locked crop for thumbnails: {err}");
                }
            }
        }
    }

    /// Sets the frame the video shows now as its thumbnail, removes the old thumbnails, and makes a new one at the
    /// thumbnail bar's current size. The frame number is kept with the video's metadata for later sizes.
    pub fn set_thumbnail_frame(&self) {
        let imp = self.imp();
        let stream = imp.media.borrow().as_ref().and_then(|media| media.downcast_ref::<crate::mpv::MpvStream>()).cloned();
        let Some(stream) = stream else {
            self.announce("Choosing a thumbnail frame needs a video played by mpv", true);
            return;
        };
        let Some(frame) = stream.frame_number() else {
            self.announce("The video's frame number is not known yet", true);
            return;
        };
        let Some(path) = self.shown_path() else { return };
        let mtime = crate::fs::thumbnail::stamp(&path);
        let pixels = imp.thumbnail_bar.thumbnail_size() * imp.thumbnail_bar.scale_factor();
        let weak = self.downgrade();
        Thumbnails::shared().set_frame(&path, mtime, frame, pixels, move || {
            if let Some(viewer) = weak.upgrade() {
                viewer.imp().thumbnail_bar.refresh();
            }
        });
        self.announce(&format!("Thumbnail frame set to {frame}"), false);
    }

    /// Repeats the video shown, or stops repeating it. The setting applies to later videos too.
    pub fn toggle_repeat(&self) {
        let imp = self.imp();
        let repeat = !imp.repeat.get();
        imp.repeat.set(repeat);
        if let Some(media) = imp.media.borrow().as_ref() {
            media.set_loop(repeat);
        }
    }

    /// Makes the item shown a favourite, or takes it back, and has the browse views show the change.
    pub fn toggle_favourite(&self) {
        let Some(path) = self.shown_path() else { return };
        let Some(favourites) = Favourites::shared() else {
            self.announce("The favourites are unavailable", true);
            return;
        };
        let favourite = !favourites.contains(&path).unwrap_or(false);
        if let Err(err) = favourites.set(&path, favourite) {
            self.announce(&format!("Could not save the favourite: {err}"), true);
            return;
        }
        self.imp().controls.set_favourite(favourite);
        self.refresh_overlay();
        crate::services::remote::favourite_changed(&path, favourite);
        self.announce(if favourite { "Added to favourites" } else { "Removed from favourites" }, false);
        self.emit_by_name::<()>("favourite-changed", &[]);
    }

    /// Fills the status bar again for the item shown, as what it shows of it — its tags among them — changed.
    pub fn refresh_item_status(&self) {
        self.refresh_status();
    }

    /// Shows on the favourite button whether the item shown is a favourite.
    pub fn refresh_favourite(&self) {
        let favourite = self.shown_path().is_some_and(|path| is_favourite(&path));
        self.imp().controls.set_favourite(favourite);
        self.imp().thumbnail_bar.refresh_favourites();
    }

    /// Calls `callback` when the viewer makes its item a favourite or takes it back.
    pub fn connect_favourite_changed<F: Fn(&Self) + 'static>(&self, callback: F) -> glib::SignalHandlerId {
        self.connect_local("favourite-changed", false, move |values| {
            callback(&values[0].get::<MediaViewer>().expect("viewer argument"));
            None
        })
    }

    /// Runs a slideshow, or stops it: the next item is shown when a video ends or a picture has been up for the slideshow
    /// delay.
    pub fn toggle_auto_advance(&self) {
        let imp = self.imp();
        imp.auto_advance.set(!imp.auto_advance.get());
        imp.controls.set_auto_advance(imp.auto_advance.get());
        // The controls with the button are hidden for a picture, so the change is said here too.
        self.announce(if imp.auto_advance.get() { "Slideshow on" } else { "Slideshow off" }, false);
        self.arm_slideshow();
    }

    /// How much of the wait before the slideshow moves on is left, from 0 to 1, and the whole seconds left, while it waits.
    fn slideshow_left(&self) -> Option<(f64, u32)> {
        let imp = self.imp();
        let started = imp.slideshow_started.get()?;
        let total = f64::from(imp.slideshow_delay.get().max(1));
        let remaining = (total - started.elapsed().as_secs_f64()).clamp(0.0, total);
        Some((remaining / total, remaining.ceil() as u32))
    }

    /// Sets whether the slideshow shows the items in a random order.
    pub fn set_slideshow_shuffle(&self, shuffle: bool) {
        let imp = self.imp();
        if imp.slideshow_shuffle.replace(shuffle) != shuffle {
            imp.shuffle_left.take();
        }
    }

    /// Moves the slideshow on: to the next item, or with shuffle on to a random one that has not been shown in this pass
    /// through the folder. Once every item has been shown, a new pass begins, so the slideshow goes on for as long as it runs.
    fn advance_slideshow(&self) {
        let imp = self.imp();
        if !imp.slideshow_shuffle.get() {
            self.step(true);
            return;
        }
        let len = imp.paths.borrow().len();
        let current = imp.index.get();
        if len < 2 {
            return;
        }
        let next = {
            let mut left = imp.shuffle_left.borrow_mut();
            // What was left of the pass may have been shown by stepping since, or no longer be there.
            left.retain(|&index| index != current && index < len);
            if left.is_empty() {
                *left = shuffled_others(len, current, |bound| glib::random_int_range(0, bound as i32) as usize);
            }
            left.pop()
        };
        if let Some(next) = next {
            self.delay_next_video();
            self.load(next);
        }
    }

    /// Sets how long a picture stays up, in seconds, while a slideshow runs.
    pub fn set_slideshow_delay(&self, seconds: i32) {
        // Every viewer setting is applied again when one changes, so a wait is not restarted unless its length is.
        if self.imp().slideshow_delay.replace(seconds.max(1) as u32) != seconds.max(1) as u32 {
            self.arm_slideshow();
        }
    }

    /// Stops the wait to move on from the picture shown.
    fn cancel_slideshow(&self) {
        if let Some(source) = self.imp().slideshow_timer.take() {
            source.remove();
        }
        self.imp().slideshow_started.set(None);
    }

    /// Starts the wait to move on from the picture shown, over again, if a slideshow runs and a picture is up. A video
    /// moves on when it ends, so it has no wait.
    fn arm_slideshow(&self) {
        let imp = self.imp();
        self.cancel_slideshow();
        let picture = imp.media.borrow().is_none() && imp.paths.borrow().get(imp.index.get()).is_some_and(|path| !is_video(path));
        if !imp.auto_advance.get() || imp.suspended.get() || !picture {
            return;
        }
        let weak = self.downgrade();
        let wait = std::time::Duration::from_secs(u64::from(imp.slideshow_delay.get().max(1)));
        let source = glib::timeout_add_local_once(wait, move || {
            let Some(viewer) = weak.upgrade() else { return };
            viewer.imp().slideshow_timer.take();
            viewer.imp().slideshow_started.set(None);
            viewer.advance_slideshow();
        });
        imp.slideshow_timer.replace(Some(source));
        imp.slideshow_started.set(Some(std::time::Instant::now()));
    }

    /// Keeps the controls and the title shown, or lets them hide again.
    pub fn toggle_pinned(&self) {
        let imp = self.imp();
        imp.pin_button.set_active(!imp.pinned.get());
    }

    /// Shows the zoom level always, never, or once the picture is zoomed by hand.
    pub fn set_zoom_indicator(&self, indicator: ZoomIndicator) {
        self.imp().zoom_indicator.set(indicator);
        self.update_zoom_indicator();
    }

    /// Shows the zoom level as the setting asks, for a picture. A video has no zoom level to show.
    fn update_zoom_indicator(&self) {
        let imp = self.imp();
        let shown = match imp.zoom_indicator.get() {
            ZoomIndicator::On => true,
            ZoomIndicator::Off => false,
            ZoomIndicator::Auto => imp.canvas.is_zoomed(),
        };
        imp.zoom_box.set_visible(shown && imp.media.borrow().is_none() && !imp.edit_mode.get());
    }

    /// Hides the pointer over the viewer once it has been still for a while, when `on`. Otherwise it is always shown.
    pub fn set_auto_hide_cursor(&self, on: bool) {
        self.imp().auto_hide_cursor.set(on);
        self.wake_cursor();
    }

    /// Shows the pointer, and hides it again after it has been still, when the cursor is set to hide.
    fn wake_cursor(&self) {
        let imp = self.imp();
        if let Some(source) = imp.cursor_hide.take() {
            source.remove();
        }
        self.set_cursor(None);
        if !imp.auto_hide_cursor.get() {
            return;
        }
        let weak = self.downgrade();
        let source = glib::timeout_add_local_once(std::time::Duration::from_millis(CURSOR_HIDE_MS), move || {
            let Some(viewer) = weak.upgrade() else { return };
            viewer.imp().cursor_hide.take();
            viewer.set_cursor(gdk::Cursor::from_name("none", None).as_ref());
        });
        imp.cursor_hide.replace(Some(source));
    }

    /// Notes whether the window is fullscreen, which decides where the header goes.
    pub fn set_fullscreen(&self, fullscreen: bool) {
        self.imp().fullscreen.set(fullscreen);
        self.place_header();
        self.place_status_bar();
        self.refresh_overlay();
    }

    /// Floats the header over the picture, sliding down only while the pointer is near the top, when the
    /// window is fullscreen and the header is not pinned; otherwise it sits above the picture, always shown.
    fn place_header(&self) {
        let imp = self.imp();
        let header = &*imp.header;
        let floating = imp.fullscreen.get() && !imp.pinned.get() && !imp.edit_mode.get();
        let overlay = imp.overlay.upcast_ref::<gtk::Widget>();
        let in_overlay = header.parent().as_ref() == Some(overlay);
        if let Some(source) = imp.header_hide.take() {
            source.remove();
        }
        if floating && !in_overlay {
            if header.parent().is_some() {
                imp.header_dock.remove(header);
            }
            // It starts hidden and slides in from the top once the pointer reaches it.
            header.set_reveal_child(false);
            imp.overlay.add_overlay(header);
        } else if !floating && (in_overlay || header.parent().is_none()) {
            if in_overlay {
                imp.overlay.remove_overlay(header);
            }
            imp.header_dock.append(header);
        }
        if floating {
            imp.header_bar.add_css_class("floating");
        } else {
            imp.header_bar.remove_css_class("floating");
            header.set_reveal_child(true);
        }
    }

    /// Shows a band along `side` of the picture, where the thumbnail bar would go if it were dropped now, or takes it away
    /// for `None`.
    fn show_drop_indicator(&self, side: Option<gtk::PositionType>) {
        let Some(indicator) = self.imp().drop_indicator.get() else { return };
        let Some(side) = side else {
            indicator.set_visible(false);
            return;
        };
        let horizontal = matches!(side, gtk::PositionType::Top | gtk::PositionType::Bottom);
        for class in ["side-top", "side-bottom", "side-left", "side-right"] {
            indicator.remove_css_class(class);
        }
        indicator.add_css_class(&format!("side-{}", side_name(side)));
        let (halign, valign) = match side {
            gtk::PositionType::Top => (gtk::Align::Fill, gtk::Align::Start),
            gtk::PositionType::Left => (gtk::Align::Start, gtk::Align::Fill),
            gtk::PositionType::Right => (gtk::Align::End, gtk::Align::Fill),
            _ => (gtk::Align::Fill, gtk::Align::End),
        };
        indicator.set_halign(halign);
        indicator.set_valign(valign);
        // As thick as the bar is, so it shows how much room it takes.
        let thickness = self.imp().thumbnail_bar.measure(if horizontal { gtk::Orientation::Vertical } else { gtk::Orientation::Horizontal }, -1).1.max(48);
        indicator.set_size_request(if horizontal { -1 } else { thickness }, if horizontal { thickness } else { -1 });
        indicator.set_visible(true);
    }

    /// Sets whether the thumbnail bar slides in and out, and how long that takes, in milliseconds.
    pub fn set_bar_animation(&self, enabled: bool, millis: u32) {
        let duration = if enabled { millis } else { 0 };
        self.imp().bar_revealer.set_transition_duration(duration);
        self.imp().bar_dock.set_transition_duration(duration);
    }

    /// Plays later videos with libmpv, or with GTK's own media backend.
    pub fn set_use_mpv(&self, use_mpv: bool) {
        self.imp().use_mpv.set(use_mpv);
    }

    /// Gives later videos played by mpv the mpv command line options in `options`.
    pub fn set_mpv_options(&self, options: &str) {
        self.imp().mpv_options.replace(options.to_owned());
    }

    /// Sets how videos played by mpv are framed: cropped to their picture, and over a blurred backdrop. The video shown is
    /// framed that way now.
    pub fn set_framing(&self, framing: crate::mpv::Framing) {
        let imp = self.imp();
        if imp.framing.replace(framing) == framing {
            return;
        }
        if let Some(stream) = imp.media.borrow().as_ref().and_then(|media| media.downcast_ref::<crate::mpv::MpvStream>()) {
            stream.set_framing(framing);
        }
    }

    /// Sets which of a file's settings are kept for it.
    pub fn set_remember(&self, remember: Remember) {
        self.imp().remember.set(remember);
    }

    /// Sets the output aspect ratio of the video shown, as one of the common ratios or `auto` for the video's own, and
    /// returns the ratio as it is now. Only the mpv player can change it.
    pub fn set_aspect(&self, aspect: &str) -> String {
        let aspect = crate::mpv::framing::aspect_from_name(aspect).map(|_| aspect.to_owned());
        self.imp().aspect.replace(aspect.clone());
        let stream = self.imp().media.borrow().as_ref().and_then(|media| media.downcast_ref::<crate::mpv::MpvStream>().cloned());
        if let Some(stream) = stream {
            stream.set_aspect(aspect.as_deref().and_then(crate::mpv::framing::aspect_from_name));
        }
        aspect.unwrap_or_else(|| "auto".to_owned())
    }

    /// Moves the output aspect ratio of the video shown one step forward or back through the common ratios, which wrap
    /// round, or gives the video its own back for `reset`. Returns the ratio it settles on.
    pub fn cycle_aspect(&self, direction: &str) -> String {
        use crate::keybindings::actions::ASPECT_TARGETS;
        if direction == "reset" {
            return self.set_aspect("auto");
        }
        let current = self.imp().aspect.borrow().clone();
        let index = current
            .as_deref()
            .and_then(|current| ASPECT_TARGETS.iter().position(|(name, _)| *name == current))
            .unwrap_or(0);
        let len = ASPECT_TARGETS.len();
        let (next, _) = ASPECT_TARGETS[if direction == "backward" { (index + len - 1) % len } else { (index + 1) % len }];
        self.set_aspect(next)
    }

    /// Sets the application volume, which a video without a volume of its own follows.
    pub fn set_app_volume(&self, volume: f64) {
        let imp = self.imp();
        let volume = volume.clamp(0.0, MAX_VOLUME);
        if (imp.app_volume.get() - volume).abs() < 1e-9 {
            return;
        }
        imp.app_volume.set(volume);
        // The video shown follows the application volume only while it has none of its own.
        if !imp.audio_own.get() && imp.media.borrow().is_some() {
            let muted = imp.controls.audio().1;
            imp.controls.set_audio(volume, muted);
        }
    }

    /// Changes the application volume by `delta`, and keeps it for the videos that start at it.
    pub fn adjust_app_volume(&self, delta: f64) {
        let imp = self.imp();
        let volume = (imp.app_volume.get() + delta).clamp(0.0, MAX_VOLUME);
        if let Err(err) = crate::settings::app_settings().set_double("video.app-volume", volume) {
            eprintln!("rsimgv: could not save the application volume: {err}");
        }
        self.set_app_volume(volume);
        // The volume display comes up whether or not the video shown follows the application volume, as it shows both.
        if imp.media.borrow().is_some() {
            self.note_change(Trigger::Volume);
        }
    }

    /// Changes the volume of the video shown by `delta`.
    pub fn adjust_volume(&self, delta: f64) {
        self.imp().controls.adjust_volume(delta);
        // The volume display comes up whether or not the volume moved, as it does at either end of the scale.
        if self.imp().media.borrow().is_some() {
            self.note_change(Trigger::Volume);
        }
    }

    /// Changes the turn and mirror of the picture or video shown with `change`. A picture is redrawn from its pixels
    /// and a video gets a filter.
    pub fn reorient(&self, change: impl FnOnce(Orientation) -> Orientation) {
        let imp = self.imp();
        if imp.edit_mode.get() {
            return;
        }
        let stream = imp.media.borrow().as_ref().and_then(|media| media.downcast_ref::<crate::mpv::MpvStream>().cloned());
        match stream {
            Some(stream) => stream.set_orientation(change(stream.orientation())),
            None if imp.media.borrow().is_none() => imp.canvas.set_orientation(change(imp.canvas.orientation())),
            None => {}
        }
    }

    /// Whether the image viewer is in edit mode.
    pub fn is_editing_image(&self) -> bool {
        self.imp().edit_mode.get()
    }

    /// Whether a crop selection is being shown in edit mode.
    pub fn is_cropping_image(&self) -> bool {
        self.imp().edit_mode.get() && self.imp().canvas.is_cropping()
    }

    /// Whether the picture shown can be edited in place: a local picture in a format the editor writes.
    fn can_edit_image(&self) -> bool {
        let imp = self.imp();
        imp.media.borrow().is_none()
            && imp.canvas.texture().is_some()
            && self
                .shown_path()
                .and_then(|path| path.as_local_path().and_then(|path| edit::save_format(path).map(|_| ())))
                .is_some()
    }

    /// Enters edit mode for the picture shown, decoding it from its file. Only pictures can be edited.
    pub fn begin_image_edit(&self) {
        let imp = self.imp();
        if imp.edit_mode.get() || imp.edit_busy.get() {
            return;
        }
        if imp.media.borrow().is_some() {
            self.announce("Only pictures can be edited", true);
            return;
        }
        let Some(path) = self.shown_path() else { return };
        let Some(local) = path.as_local_path().map(std::path::Path::to_path_buf) else {
            self.announce("Only local pictures can be edited", true);
            return;
        };
        if edit::save_format(&local).is_none() {
            self.announce("This picture's format cannot be edited in place", true);
            return;
        }
        let Some(original_texture) = imp.canvas.texture() else { return };
        let orientation = imp.canvas.orientation();
        let placement = imp.canvas.full_placement();
        let generation = imp.edit_generation.get() + 1;
        imp.edit_generation.set(generation);
        imp.edit_busy.set(true);
        imp.edit_button.set_sensitive(false);
        imp.edit_box.set_visible(false);
        let weak = self.downgrade();
        let expected_path = path.clone();
        glib::spawn_future_local(async move {
            let decoded = gio::spawn_blocking(move || Raster::from_file(&local).map(|raster| raster.oriented(orientation))).await;
            let decoded = match decoded {
                Ok(result) => result,
                Err(_) => Err("the picture could not be decoded".to_owned()),
            };
            let Some(viewer) = weak.upgrade() else { return };
            let imp = viewer.imp();
            imp.edit_busy.set(false);
            imp.edit_button.set_sensitive(true);
            if imp.edit_generation.get() != generation || viewer.shown_path().as_ref() != Some(&expected_path) || imp.media.borrow().is_some() {
                viewer.update_edit_controls();
                return;
            }
            match decoded {
                Ok(raster) => viewer.enter_edit_mode(raster, original_texture, orientation, placement),
                Err(err) => {
                    viewer.update_edit_controls();
                    viewer.announce(&format!("Could not open the picture for editing: {err}"), true);
                }
            }
        });
    }

    fn enter_edit_mode(&self, raster: Raster, original_texture: gdk::Texture, orientation: Orientation, placement: Placement) {
        let imp = self.imp();
        imp.edit_mode.set(true);
        let split = &imp.playlist_split;
        imp.edit_playlist_was_shown.set(split.show_sidebar());
        if split.show_sidebar() {
            split.set_show_sidebar(false);
        }
        let bar_state = (
            imp.bar_side.get().unwrap_or(gtk::PositionType::Bottom),
            imp.bar_shown.get(),
            imp.bar_overlay.get(),
            imp.bar_pinned.get(),
        );
        imp.edit_bar_state.set(Some(bar_state));
        self.set_thumbnail_bar(bar_state.0, false, bar_state.2, bar_state.3);
        imp.canvas.set_underlay(false);
        imp.canvas.set_compare(None);
        imp.comparing.set(false);
        imp.canvas.set_texture(Some(raster.texture()));
        imp.canvas.set_orientation(Orientation::default());
        imp.canvas.set_fit(Fit::Window);
        imp.edit_state.replace(Some(EditState::new(raster)));
        imp.edit_original.replace(Some(EditOriginal { texture: original_texture, orientation, placement }));
        self.pause_watch_session();
        imp.crop_toolbar.set_visible(false);
        imp.edit_crop_syncing.set(true);
        imp.crop_aspect.set_selected(0);
        imp.edit_crop_syncing.set(false);
        self.place_header();
        self.update_edit_controls();
        self.update_zoom_indicator();
    }

    /// Leaves edit mode's temporary UI: brings back the sidebars, thumbnail bar and blurred background.
    fn leave_edit_chrome(&self) {
        let imp = self.imp();
        if imp.canvas.is_cropping() {
            imp.canvas.end_crop();
        }
        imp.crop_toolbar.set_visible(false);
        imp.edit_mode.set(false);
        imp.edit_busy.set(false);
        imp.edit_generation.set(imp.edit_generation.get() + 1);
        let playlist_shown = imp.edit_playlist_was_shown.replace(false);
        imp.playlist_split.set_show_sidebar(playlist_shown);
        if let Some((side, shown, overlay, pinned)) = imp.edit_bar_state.replace(None) {
            self.set_thumbnail_bar(side, shown, overlay, pinned);
        }
        imp.canvas.set_underlay(imp.blurred_background.get());
        self.place_header();
        self.update_edit_controls();
        self.update_zoom_indicator();
    }

    /// Leaves edit mode, throwing away the changes. Returns whether the viewer was editing.
    pub fn cancel_image_edit(&self) -> bool {
        self.cancel_image_edit_inner(true)
    }

    fn cancel_image_edit_inner(&self, announce: bool) -> bool {
        let imp = self.imp();
        if !imp.edit_mode.get() {
            return false;
        }
        let dirty = imp.edit_state.borrow().as_ref().is_some_and(EditState::dirty);
        let original = imp.edit_original.borrow_mut().take();
        imp.edit_state.take();
        self.leave_edit_chrome();
        if let Some(original) = original {
            imp.canvas.set_texture(Some(original.texture));
            imp.canvas.set_orientation(original.orientation);
            imp.canvas.restore(original.placement);
            imp.canvas.set_underlay(imp.blurred_background.get());
        }
        if announce {
            if dirty {
                self.announce("Image changes discarded", false);
            }
            self.begin_watch_session();
        }
        true
    }

    /// Whether edit mode has changes that have not been saved.
    pub fn has_unsaved_image_changes(&self) -> bool {
        let imp = self.imp();
        imp.edit_mode.get() && imp.edit_state.borrow().as_ref().is_some_and(EditState::dirty)
    }

    /// Brings the header's edit controls, and their sensitivity, in line with edit mode and the canvas.
    fn update_edit_controls(&self) {
        let imp = self.imp();
        let editing = imp.edit_mode.get();
        let cropping = imp.canvas.is_cropping();
        let busy = imp.edit_busy.get();
        imp.edit_box.set_visible(editing);
        imp.edit_button.set_visible(!editing && self.can_edit_image());
        imp.edit_button.set_sensitive(!busy);
        imp.pin_button.set_visible(!editing);
        imp.fullscreen_button.set_visible(!editing);
        let enabled = !busy && !cropping;
        for button in [
            &imp.edit_rotate_ccw_button,
            &imp.edit_rotate_cw_button,
            &imp.edit_flip_h_button,
            &imp.edit_flip_v_button,
            &imp.edit_resize_button,
        ] {
            button.set_sensitive(enabled);
        }
        imp.edit_crop_button.set_sensitive(!busy);
        let (dirty, can_undo, can_redo) = imp
            .edit_state
            .borrow()
            .as_ref()
            .map_or((false, false, false), |state| (state.dirty(), state.can_undo(), state.can_redo()));
        let can_save = !busy && !cropping && dirty;
        imp.edit_save_button.set_sensitive(can_save);
        imp.edit_save_as_button.set_sensitive(can_save);
        imp.edit_undo_button.set_sensitive(enabled && can_undo);
        imp.edit_redo_button.set_sensitive(enabled && can_redo);
        imp.crop_toolbar.set_sensitive(!busy);
        imp.crop_apply_button.set_sensitive(!busy);
        imp.crop_cancel_button.set_sensitive(!busy);
        if let Some(drag) = imp.file_drag.borrow().as_ref() {
            let attached = imp.file_drag_attached.get();
            if cropping && attached {
                imp.pages.remove_controller(drag);
                imp.file_drag_attached.set(false);
            } else if !cropping && !attached {
                imp.pages.add_controller(drag.clone());
                imp.file_drag_attached.set(true);
            }
        }
        if editing {
            imp.edit_crop_button.set_tooltip_text(Some(if cropping { "Cancel crop selection" } else { "Crop picture" }));
        }
    }

    /// Runs `operation` on the picture being edited on a worker thread, then shows the result on the canvas.
    fn run_edit_operation<F>(&self, operation: F)
    where
        F: FnOnce(Raster) -> Result<Raster, String> + Send + 'static,
    {
        let imp = self.imp();
        if !imp.edit_mode.get() || imp.edit_busy.get() || imp.canvas.is_cropping() {
            return;
        }
        let Some(raster) = imp.edit_state.borrow().as_ref().map(|state| state.raster.clone()) else { return };
        imp.edit_busy.set(true);
        self.update_edit_controls();
        let generation = imp.edit_generation.get();
        let weak = self.downgrade();
        glib::spawn_future_local(async move {
            let result = gio::spawn_blocking(move || operation(raster))
                .await
                .unwrap_or_else(|_| Err("the edit did not finish".to_owned()));
            let Some(viewer) = weak.upgrade() else { return };
            let imp = viewer.imp();
            if imp.edit_generation.get() != generation || !imp.edit_mode.get() {
                return;
            }
            imp.edit_busy.set(false);
            match result {
                Ok(raster) => viewer.finish_edit_operation(raster),
                Err(err) => {
                    viewer.announce(&format!("Could not edit the picture: {err}"), true);
                    viewer.update_edit_controls();
                }
            }
        });
    }

    fn finish_edit_operation(&self, raster: Raster) {
        let imp = self.imp();
        if let Some(state) = imp.edit_state.borrow_mut().as_mut() {
            state.record(raster.clone());
        }
        self.show_edit_raster(raster);
    }

    /// Shows `raster` on the canvas while the edit session continues.
    fn show_edit_raster(&self, raster: Raster) {
        let imp = self.imp();
        imp.canvas.set_texture(Some(raster.texture()));
        imp.canvas.set_orientation(Orientation::default());
        imp.canvas.set_fit(Fit::Window);
        imp.canvas.set_underlay(false);
        self.update_edit_controls();
        self.update_zoom_indicator();
    }

    /// Undoes the last change made in this editing session, if there is one.
    pub fn edit_undo(&self) {
        let imp = self.imp();
        if !imp.edit_mode.get() || imp.edit_busy.get() || imp.canvas.is_cropping() {
            return;
        }
        let raster = imp.edit_state.borrow_mut().as_mut().and_then(EditState::undo);
        if let Some(raster) = raster {
            self.show_edit_raster(raster);
        }
    }

    /// Redoes the last change undone in this editing session, if there is one.
    pub fn edit_redo(&self) {
        let imp = self.imp();
        if !imp.edit_mode.get() || imp.edit_busy.get() || imp.canvas.is_cropping() {
            return;
        }
        let raster = imp.edit_state.borrow_mut().as_mut().and_then(EditState::redo);
        if let Some(raster) = raster {
            self.show_edit_raster(raster);
        }
    }

    /// Turns the picture being edited a quarter turn.
    pub fn edit_rotate(&self, clockwise: bool) {
        self.edit_rotate_by(if clockwise { 1 } else { -1 });
    }

    /// Turns the picture being edited by a number of quarter turns clockwise, or counter-clockwise for a negative number.
    pub fn edit_rotate_by(&self, quarters: i32) {
        if !self.imp().edit_mode.get() || self.imp().canvas.is_cropping() {
            return;
        }
        let steps = quarters.rem_euclid(4);
        if steps == 0 {
            return;
        }
        self.run_edit_operation(move |raster| {
            Ok(match steps {
                1 => raster.rotate_clockwise(),
                2 => raster.oriented(Orientation::default().rotated_clockwise().rotated_clockwise()),
                3 => raster.rotate_counter_clockwise(),
                _ => raster,
            })
        });
    }

    /// Mirrors the picture being edited, left to right or top to bottom.
    pub fn edit_flip(&self, horizontal: bool) {
        if !self.imp().edit_mode.get() || self.imp().canvas.is_cropping() {
            return;
        }
        self.run_edit_operation(move |raster| Ok(if horizontal { raster.flip_horizontal() } else { raster.flip_vertical() }));
    }

    /// Starts selecting the crop of the picture being edited, showing the crop toolbar.
    pub fn start_edit_crop(&self) {
        let imp = self.imp();
        if !imp.edit_mode.get() || imp.edit_busy.get() || imp.canvas.is_cropping() {
            return;
        }
        if imp.canvas.begin_crop().is_none() {
            return;
        }
        imp.edit_crop_syncing.set(true);
        imp.crop_aspect.set_selected(0);
        imp.edit_crop_syncing.set(false);
        imp.crop_toolbar.set_visible(true);
        self.sync_crop_fields();
        self.update_edit_controls();
    }

    /// Stops selecting the crop without cropping, hiding the crop toolbar.
    pub fn cancel_edit_crop(&self) -> bool {
        if !self.imp().canvas.is_cropping() {
            return false;
        }
        self.cancel_edit_crop_ui();
        true
    }

    fn cancel_edit_crop_ui(&self) {
        let imp = self.imp();
        imp.canvas.end_crop();
        imp.crop_toolbar.set_visible(false);
        imp.edit_crop_syncing.set(true);
        imp.crop_aspect.set_selected(0);
        imp.edit_crop_syncing.set(false);
        self.update_edit_controls();
    }

    /// Crops the picture being edited to the selection, if it is not already the whole picture.
    pub fn apply_edit_crop(&self) {
        let imp = self.imp();
        if !imp.edit_mode.get() || imp.edit_busy.get() {
            return;
        }
        let Some(crop) = imp.canvas.crop_box() else { return };
        let Some(source) = imp.edit_state.borrow().as_ref().map(|state| (state.raster.width, state.raster.height)) else { return };
        let crop = crop.clamped(source);
        self.cancel_edit_crop_ui();
        if crop.is_full(source) {
            self.update_edit_controls();
            return;
        }
        self.run_edit_operation(move |raster| Ok(raster.crop(crop)));
    }

    /// Updates the crop toolbar's fields from the canvas selection.
    fn sync_crop_fields(&self) {
        let imp = self.imp();
        if imp.edit_crop_syncing.get() {
            return;
        }
        let Some(crop) = imp.canvas.crop_box() else { return };
        let Some((source_width, source_height)) = imp.edit_state.borrow().as_ref().map(|state| (state.raster.width, state.raster.height)) else {
            return;
        };
        imp.edit_crop_syncing.set(true);
        imp.crop_x.set_range(0.0, f64::from((source_width - 1).max(0)));
        imp.crop_y.set_range(0.0, f64::from((source_height - 1).max(0)));
        imp.crop_w.set_range(1.0, f64::from(source_width.max(1)));
        imp.crop_h.set_range(1.0, f64::from(source_height.max(1)));
        imp.crop_x.set_value(f64::from(crop.x));
        imp.crop_y.set_value(f64::from(crop.y));
        imp.crop_w.set_value(f64::from(crop.width));
        imp.crop_h.set_value(f64::from(crop.height));
        imp.edit_crop_syncing.set(false);
        imp.crop_apply_button.set_sensitive(!crop.is_full((source_width, source_height)));
    }

    fn crop_field_changed(&self, field: CropField) {
        let imp = self.imp();
        if imp.edit_crop_syncing.get() {
            return;
        }
        let Some(crop) = imp.canvas.crop_box() else { return };
        let Some((source_width, source_height)) = imp.edit_state.borrow().as_ref().map(|state| (state.raster.width, state.raster.height)) else {
            return;
        };
        let source = (source_width, source_height);
        let value = match field {
            CropField::X => imp.crop_x.value(),
            CropField::Y => imp.crop_y.value(),
            CropField::Width => imp.crop_w.value(),
            CropField::Height => imp.crop_h.value(),
        };
        let value = value.round() as i32;
        let ratio = imp.canvas.crop_aspect();
        let updated = match field {
            CropField::X => crop.with_x(value, source),
            CropField::Y => crop.with_y(value, source),
            CropField::Width => crop.with_width(value, ratio, source),
            CropField::Height => crop.with_height(value, ratio, source),
        };
        imp.canvas.set_crop_box(updated);
        self.sync_crop_fields();
    }

    fn crop_aspect_changed(&self) {
        let imp = self.imp();
        if imp.edit_crop_syncing.get() {
            return;
        }
        let Some((source_width, source_height)) = imp.edit_state.borrow().as_ref().map(|state| (state.raster.width, state.raster.height)) else {
            return;
        };
        let index = imp.crop_aspect.selected() as usize;
        let ratio = edit::aspect_ratio(index, (source_width, source_height));
        imp.canvas.set_crop_aspect(ratio);
        self.sync_crop_fields();
    }

    /// Opens the resize dialog for the picture being edited.
    pub fn open_resize_dialog(&self) {
        let imp = self.imp();
        if !imp.edit_mode.get() || imp.edit_busy.get() || imp.canvas.is_cropping() {
            return;
        }
        let Some(source) = imp.edit_state.borrow().as_ref().map(|state| (state.raster.width, state.raster.height)) else { return };
        let weak = self.downgrade();
        image_edit::present_resize_dialog(self, source, move |width, height, filter: ResizeFilter| {
            if let Some(viewer) = weak.upgrade() {
                viewer.edit_resize(width, height, filter);
            }
        });
    }

    fn edit_resize(&self, width: i32, height: i32, filter: ResizeFilter) {
        self.run_edit_operation(move |raster| raster.resize(width, height, filter));
    }

    /// Saves the edited picture over its file and leaves edit mode. Only changes already made are saved;
    /// editing itself never writes to disk.
    pub fn save_image_edit(&self) {
        let imp = self.imp();
        if !imp.edit_mode.get() || imp.edit_busy.get() || imp.canvas.is_cropping() {
            return;
        }
        let Some((raster, dirty)) = imp.edit_state.borrow().as_ref().map(|state| (state.raster.clone(), state.dirty())) else { return };
        if !dirty {
            return;
        }
        let Some(path) = self.shown_path() else { return };
        let Some(local) = path.as_local_path().map(std::path::Path::to_path_buf) else {
            self.announce("Only local pictures can be saved", true);
            return;
        };
        if edit::save_format(&local).is_none() {
            self.announce("This picture's format cannot be saved", true);
            return;
        }
        self.write_edited_picture(raster, local, false);
    }

    /// Asks where to save the edited picture, then writes it there in the format the file name names and
    /// leaves edit mode. The new file becomes the picture the viewer shows.
    pub fn save_image_edit_as(&self) {
        let imp = self.imp();
        if !imp.edit_mode.get() || imp.edit_busy.get() || imp.canvas.is_cropping() {
            return;
        }
        let Some(dirty) = imp.edit_state.borrow().as_ref().map(EditState::dirty) else { return };
        if !dirty {
            return;
        }
        let Some(path) = self.shown_path() else { return };
        let Some(local) = path.as_local_path().map(std::path::Path::to_path_buf) else {
            self.announce("Only local pictures can be saved", true);
            return;
        };
        let initial_name = local
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "picture.png".to_owned());
        let filters = gio::ListStore::new::<gtk::FileFilter>();
        let filter = gtk::FileFilter::new();
        filter.set_name(Some("Pictures"));
        for suffix in ["png", "jpg", "jpeg", "jpe", "webp", "tif", "tiff", "bmp"] {
            filter.add_suffix(suffix);
        }
        filters.append(&filter);
        let dialog = gtk::FileDialog::builder().title("Save Picture As").initial_name(&initial_name).filters(&filters).build();
        if let Some(folder) = local.parent() {
            dialog.set_initial_folder(Some(&gio::File::for_path(folder)));
        }
        let weak = self.downgrade();
        let parent = self.root().and_downcast::<gtk::Window>();
        dialog.save(parent.as_ref(), None::<&gio::Cancellable>, move |result| {
            let Some(destination) = result.ok().and_then(|file| file.path()) else { return };
            let Some(viewer) = weak.upgrade() else { return };
            viewer.save_edited_picture_as(&destination);
        });
    }

    fn save_edited_picture_as(&self, destination: &std::path::Path) {
        let imp = self.imp();
        if !imp.edit_mode.get() || imp.edit_busy.get() || imp.canvas.is_cropping() {
            return;
        }
        let Some((raster, dirty)) = imp.edit_state.borrow().as_ref().map(|state| (state.raster.clone(), state.dirty())) else { return };
        if !dirty {
            return;
        }
        let current = self.shown_path().and_then(|path| path.as_local_path().map(std::path::Path::to_path_buf));
        let destination = match save_as_target(destination, current.as_deref()) {
            Ok(destination) => destination,
            Err(err) => {
                self.announce(&err, true);
                return;
            }
        };
        let switch_to_saved = current.as_deref() != Some(destination.as_path());
        self.write_edited_picture(raster, destination, switch_to_saved);
    }

    /// Writes `raster` to `destination` on a worker thread. With `switch_to_saved`, the viewer then shows the
    /// saved file in place of the one it was editing.
    fn write_edited_picture(&self, raster: Raster, destination: std::path::PathBuf, switch_to_saved: bool) {
        let imp = self.imp();
        imp.edit_busy.set(true);
        self.update_edit_controls();
        let generation = imp.edit_generation.get();
        let weak = self.downgrade();
        let target = destination.clone();
        glib::spawn_future_local(async move {
            let result = gio::spawn_blocking(move || raster.save(&target))
                .await
                .unwrap_or_else(|_| Err("the picture could not be saved".to_owned()));
            let Some(viewer) = weak.upgrade() else { return };
            let imp = viewer.imp();
            if imp.edit_generation.get() != generation || !imp.edit_mode.get() {
                return;
            }
            imp.edit_busy.set(false);
            match result {
                Ok(()) => {
                    if switch_to_saved {
                        viewer.finish_save_as(destination);
                    } else {
                        viewer.finish_save_in_place();
                    }
                }
                Err(err) => {
                    viewer.announce(&format!("Could not save the picture: {err}"), true);
                    viewer.update_edit_controls();
                }
            }
        });
    }

    fn finish_save_in_place(&self) {
        let imp = self.imp();
        let raster = imp.edit_state.borrow().as_ref().map(|state| state.raster.clone());
        imp.edit_state.take();
        imp.edit_original.take();
        self.leave_edit_chrome();
        if let Some(raster) = raster {
            imp.canvas.set_texture(Some(raster.texture()));
            imp.canvas.set_orientation(Orientation::default());
            imp.canvas.set_fit(Fit::Window);
        }
        imp.prefetched.borrow_mut().clear();
        self.reload();
        self.announce("Saved changes to the picture", false);
    }

    fn finish_save_as(&self, destination: std::path::PathBuf) {
        let imp = self.imp();
        let index = imp.index.get();
        let original = imp.edit_original.borrow_mut().take();
        imp.edit_state.take();
        self.leave_edit_chrome();
        // Restore the old picture before releasing it, so its own view settings and watch time are saved
        // as they were, rather than the edited copy's.
        if let Some(original) = original {
            imp.canvas.set_texture(Some(original.texture));
            imp.canvas.set_orientation(original.orientation);
            imp.canvas.restore(original.placement);
            imp.canvas.set_underlay(imp.blurred_background.get());
        }
        self.release();
        if let Some(slot) = imp.paths.borrow_mut().get_mut(index) {
            *slot = Location::local(&destination);
        }
        let paths = imp.paths.borrow().clone();
        imp.thumbnail_bar.set_paths(&paths);
        imp.prefetched.borrow_mut().clear();
        self.load(index);
        self.announce(&format!("Saved picture as {}", destination.display()), false);
    }

    /// Zooms the picture shown in, or out.
    pub fn zoom_in(&self) {
        self.imp().canvas.zoom_in();
    }

    /// Zooms in or out a step on the point under the pointer.
    pub fn zoom_in_at_pointer(&self) {
        self.imp().canvas.zoom_in_at_pointer();
    }

    pub fn zoom_out_at_pointer(&self) {
        self.imp().canvas.zoom_out_at_pointer();
    }

    pub fn zoom_out(&self) {
        self.imp().canvas.zoom_out();
    }

    /// Shows the picture again, so that an upscaled copy made since it was shown is picked up.
    pub fn reload(&self) {
        let imp = self.imp();
        if imp.media.borrow().is_none() {
            imp.prefetched.borrow_mut().clear();
            self.load(imp.index.get());
        }
    }

    /// Switches between the picture and its upscaled copy, for this and every picture until it is switched back.
    /// Returns whether the upscaled copy is now the one shown, or `None` when the item shown has no copy to switch to.
    /// Where the copy's hash is already remembered the switch is at once, as before. Otherwise the hash runs on
    /// a worker and the switch follows it (see `ask_upscaled_copy`); the answer then says where the switch is
    /// heading, and a picture with no copy ends up unswitched, as the message cannot wait for the hash.
    pub fn toggle_upscaled(&self) -> Option<bool> {
        let imp = self.imp();
        if imp.media.borrow().is_some() {
            return None;
        }
        let path = imp.paths.borrow().get(imp.index.get()).cloned()?;
        // Switching makes the picture now preferred the other one, so the copy is shown exactly where the
        // original was preferred before the switch.
        let shown_after = imp.prefer_original.get();
        if crate::storage::upscaled::find_cached(&path).is_some() {
            self.supersede_upscaled_ask();
            self.apply_toggle_upscaled();
        } else {
            self.ask_upscaled_copy(path, |viewer| viewer.apply_toggle_upscaled());
        }
        Some(shown_after)
    }

    /// Switches the picture to whichever of it and its upscaled copy the other one is, ending any comparison.
    fn apply_toggle_upscaled(&self) {
        let imp = self.imp();
        imp.prefer_original.set(!imp.prefer_original.get());
        // Switching pictures is a choice of one of them, so it ends a comparison of the two.
        imp.comparing.set(false);
        self.reload();
    }

    /// Starts or ends showing an upscaled copy beside its original, with a divider to drag between them. It applies to
    /// each picture that has a copy until it is ended. Returns whether it is now on, or `None` when the item shown has no
    /// copy to compare with. Ending a comparison loads nothing and needs no hash; starting one hashes on a
    /// worker where the copy's hash is not already remembered, as `toggle_upscaled` does.
    pub fn toggle_compare(&self) -> Option<bool> {
        let imp = self.imp();
        if imp.media.borrow().is_some() {
            return None;
        }
        let path = imp.paths.borrow().get(imp.index.get()).cloned()?;
        if imp.comparing.get() {
            self.supersede_upscaled_ask();
            imp.comparing.set(false);
            imp.canvas.set_compare(None);
            return Some(false);
        }
        if crate::storage::upscaled::find_cached(&path).is_some() {
            self.supersede_upscaled_ask();
            self.apply_toggle_compare();
        } else {
            self.ask_upscaled_copy(path, |viewer| viewer.apply_toggle_compare());
        }
        Some(true)
    }

    /// Starts showing the upscaled copy beside its original, showing the copy first where it is not shown.
    fn apply_toggle_compare(&self) {
        let imp = self.imp();
        imp.comparing.set(true);
        if imp.upscaled_shown.get() {
            self.show_comparison();
        } else {
            // The copy is not the picture shown, so it is shown, and the comparison follows it.
            imp.prefer_original.set(false);
            self.reload();
        }
    }

    /// Drops a hash still running for an earlier switch to an upscaled copy, and stops it where it can.
    fn supersede_upscaled_ask(&self) {
        let imp = self.imp();
        imp.upscale_generation.set(imp.upscale_generation.get() + 1);
        if let Some(cancel) = imp.upscale_cancel.borrow_mut().take() {
            cancel.cancel();
        }
    }

    /// Hashes `path` on a worker thread looking for its upscaled copy, then calls `apply` on the main loop —
    /// unless another switch superseded this one, the picture shown changed, or a video took its place while
    /// the hash ran, in which case there is nothing to apply it to any more. The hash is the whole file, so
    /// it must not run here.
    fn ask_upscaled_copy(&self, path: Location, apply: impl FnOnce(&Self) + 'static) {
        let imp = self.imp();
        let generation = imp.upscale_generation.get() + 1;
        imp.upscale_generation.set(generation);
        let cancel = gio::Cancellable::new();
        if let Some(previous) = imp.upscale_cancel.borrow_mut().replace(cancel.clone()) {
            previous.cancel();
        }
        let wanted = path.clone();
        let weak = self.downgrade();
        glib::spawn_future_local(async move {
            let found = gio::spawn_blocking(move || crate::storage::upscaled::find_cancellable(&path, &cancel))
                .await
                .ok()
                .flatten()
                .is_some();
            let Some(viewer) = weak.upgrade() else { return };
            let imp = viewer.imp();
            if imp.upscale_generation.get() != generation || imp.media.borrow().is_some() || viewer.shown_path().as_ref() != Some(&wanted) {
                return;
            }
            let _ = imp.upscale_cancel.borrow_mut().take();
            if found {
                apply(&viewer);
            }
        });
    }

    /// Whether the picture shown is an upscaled copy.
    pub fn shows_upscaled(&self) -> bool {
        self.imp().upscaled_shown.get()
    }

    /// Fits the picture shown in a fit mode.
    pub fn set_fit(&self, fit: Fit) {
        self.imp().canvas.set_fit(fit);
    }

    /// Moves to the fit mode after the current one.
    pub fn cycle_fit(&self) {
        self.imp().canvas.cycle_fit();
    }

    /// Fits the picture shown again in the fit mode it was last in, undoing a zoom.
    pub fn reset_zoom(&self) {
        self.imp().canvas.reset_zoom();
    }

    /// Makes each zoom step change the scale by `percent`.
    pub fn set_zoom_step(&self, percent: i32) {
        self.imp().canvas.set_zoom_step(percent);
    }

    /// Zooms the picture by `notches` of the scroll wheel, keeping the point under the pointer in place, or zooming about
    /// the centre when `at_pointer` is off.
    pub fn zoom_wheel(&self, notches: f64, at_pointer: bool) {
        self.imp().canvas.zoom_wheel(notches, at_pointer);
    }

    /// Limits how much fitting to the window enlarges a small picture, to `factor` times its size; 0 has no limit.
    pub fn set_expand_limit(&self, factor: i32) {
        self.imp().canvas.set_expand_limit(f64::from(factor));
    }

    /// Sets where a picture shown at its own size sits: at the top, centred, or with the point under the pointer kept.
    pub fn set_original_focus(&self, focus: OriginalFocus) {
        self.imp().canvas.set_original_focus(focus);
    }

    /// Sets whether zooming out may go below the picture's own size.
    pub fn set_minimum_zoom_unlocked(&self, unlocked: bool) {
        self.imp().canvas.set_minimum_unlocked(unlocked);
    }

    /// Whether a new picture keeps the fit mode last chosen, rather than fitting the window.
    pub fn set_keep_fit(&self, keep: bool) {
        self.imp().canvas.set_keep_fit(keep);
    }

    /// Sets the fit mode a new picture gets, when it is not kept from the last one.
    pub fn set_default_fit(&self, fit: Fit) {
        self.imp().canvas.set_default_fit(fit);
    }

    /// Whether zooming and panning ease to their new place over a few frames, rather than jumping there.
    pub fn set_smooth_scrolling(&self, on: bool) {
        self.imp().canvas.set_smooth_scrolling(on);
    }

    /// Sets how pictures are resampled, nearest or linear, and whether enlarged ones are smoothed too.
    pub fn set_scaling(&self, scaling: Scaling, smooth_upscaling: bool) {
        self.imp().canvas.set_scaling(scaling, smooth_upscaling);
    }

    /// Shows a blurred, dimmed copy of the picture behind it, or not.
    pub fn set_blurred_background(&self, on: bool) {
        let imp = self.imp();
        imp.blurred_background.set(on);
        imp.canvas.set_underlay(on && !imp.edit_mode.get());
    }

    /// Pans the picture shown by `dx` and `dy` pixels.
    pub fn pan(&self, dx: f64, dy: f64) {
        self.imp().canvas.pan(dx, dy);
    }

    /// Pauses the video shown, if there is one.
    pub fn pause(&self) {
        self.imp().controls.pause();
    }

    /// Hides the viewer's item without unloading it: pauses a video and stops counting watch time, keeping everything
    /// loaded for `resume`.
    pub fn suspend(&self) {
        let imp = self.imp();
        if imp.edit_mode.get() {
            self.cancel_image_edit_inner(false);
        }
        imp.suspended.set(true);
        self.cancel_slideshow();
        let media = imp.media.borrow().clone();
        imp.resume_playing.set(media.as_ref().is_some_and(|media| media.is_playing()));
        if let Some(media) = media {
            media.pause();
        }
        self.finish_watch_session();
    }

    /// Shows the item kept by `suspend` again, playing the video if it was playing when it was hidden.
    pub fn resume(&self) {
        let imp = self.imp();
        imp.suspended.set(false);
        self.arm_slideshow();
        if imp.resume_playing.take() {
            if let Some(media) = imp.media.borrow().clone() {
                media.play();
            }
        }
        self.begin_watch_session();
    }

    /// The path of the item held, even while the viewer is suspended.
    pub fn resident_path(&self) -> Option<Location> {
        self.shown_path()
    }

    /// Plays or pauses the video shown, if there is one.
    pub fn toggle_playback(&self) {
        self.imp().controls.toggle_playing();
    }

    /// Mutes or unmutes the video shown, if there is one.
    pub fn toggle_mute(&self) {
        self.imp().controls.toggle_mute();
    }

    /// Moves the video's position by `micros` microseconds.
    /// Changes the playback speed by `change`, from the video's own speed, kept within the speeds allowed.
    pub fn adjust_speed(&self, change: f64) {
        let imp = self.imp();
        let current = imp
            .media
            .borrow()
            .as_ref()
            .and_then(|media| media.downcast_ref::<crate::mpv::MpvStream>().and_then(crate::mpv::MpvStream::speed))
            .unwrap_or(1.0);
        self.set_speed(current + change);
    }

    /// Plays the video shown at `speed` times normal speed. Only the mpv player can change speed. The speed is kept
    /// for the video when it is left.
    pub fn set_speed(&self, speed: f64) {
        use crate::keybindings::actions::{MAX_SPEED, MIN_SPEED};
        let speed = speed.clamp(MIN_SPEED, MAX_SPEED);
        let imp = self.imp();
        let stream = imp.media.borrow().as_ref().and_then(|media| media.downcast_ref::<crate::mpv::MpvStream>().cloned());
        if let Some(stream) = stream {
            stream.set_speed(speed);
            // SVP's target rate follows the speed, so its filter is rebuilt for it.
            self.apply_svp(&stream, speed, true);
        }
        // The times are shown as the time they now take.
        imp.controls.set_time_scaling(imp.scale_times.get());
        self.refresh_overlay();
    }

    /// Sets the SVP settings, and applies them to the video shown.
    pub fn set_svp(&self, config: crate::mpv::svp::Config) {
        // Every viewer setting's change arrives here, and only these need the video disturbed.
        if self.imp().svp.borrow().as_ref() == Some(&config) {
            return;
        }
        self.imp().svp.replace(Some(config));
        let stream = self.imp().media.borrow().as_ref().and_then(|media| media.downcast_ref::<crate::mpv::MpvStream>().cloned());
        if let Some(stream) = stream {
            let speed = stream.speed().unwrap_or(1.0);
            self.apply_svp(&stream, speed, false);
        }
    }

    /// Applies SVP to the video `stream` plays at `speed`, once mpv knows the video's frame rate. The filter left by the
    /// video before goes first, as this video's first frame would otherwise wait for it to load, only for it to be replaced.
    fn start_svp(&self, stream: &crate::mpv::MpvStream) {
        if let Err(err) = stream.set_interpolation_filter(crate::mpv::svp::FILTER_LABEL, None) {
            eprintln!("rsimgv: SVP could not be removed: {err}");
        }
        self.watch_seeks(stream);
        let (weak_viewer, weak_stream) = (self.downgrade(), stream.downgrade());
        let mut tries = 0;
        glib::timeout_add_local(std::time::Duration::from_millis(100), move || {
            let (Some(viewer), Some(stream)) = (weak_viewer.upgrade(), weak_stream.upgrade()) else {
                return glib::ControlFlow::Break;
            };
            tries += 1;
            if stream.fps().is_some() {
                let speed = stream.speed().unwrap_or(1.0);
                // Stepping through videos need not wait on SVP for ones that are left at once.
                viewer.hold_svp(&stream);
                viewer.apply_svp(&stream, speed, false);
                return glib::ControlFlow::Break;
            }
            if tries >= 100 {
                return glib::ControlFlow::Break;
            }
            glib::ControlFlow::Continue
        });
    }

    /// Keeps SVP out of `stream`'s video while it is skipped through: a seek takes the filter out, and it comes back once
    /// seeks have stopped for the settings' time, or when a video paused in the meantime is played.
    fn watch_seeks(&self, stream: &crate::mpv::MpvStream) {
        let weak = self.downgrade();
        stream.connect_seek_requested(move |stream| {
            let Some(viewer) = weak.upgrade() else { return };
            if viewer.imp().svp_filter.borrow().is_some() {
                viewer.hold_svp(stream);
            }
        });
        // A slow seek takes up some of the time, so it is counted again from when the seek lands.
        let weak = self.downgrade();
        stream.connect_seeking_notify(move |stream| {
            let Some(viewer) = weak.upgrade() else { return };
            if !stream.is_seeking() && viewer.imp().svp_held.get() {
                viewer.hold_svp(stream);
            }
        });
        let weak = self.downgrade();
        stream.connect_playing_notify(move |stream| {
            let Some(viewer) = weak.upgrade() else { return };
            let imp = viewer.imp();
            if stream.is_playing() && imp.svp_held.get() && imp.svp_timer.borrow().is_none() {
                viewer.end_svp_wait(stream);
            }
        });
    }

    /// Takes the video's SVP filter out for the settings' time after a seek, if they ask for that.
    fn hold_svp(&self, stream: &crate::mpv::MpvStream) {
        let imp = self.imp();
        let delay = imp.svp.borrow().as_ref().filter(|config| config.enabled).and_then(|config| config.seek_bypass);
        let Some(delay) = delay else { return };
        imp.svp_held.set(true);
        if let Err(err) = stream.set_interpolation_filter(crate::mpv::svp::FILTER_LABEL, None) {
            eprintln!("rsimgv: SVP could not be removed: {err}");
        }
        self.arm_svp_timer(stream, delay);
    }

    /// Puts the video's SVP filter in place, now the wait for it is over. A video held back and paused waits to be played,
    /// as each seek made while paused would have to wait for the filter otherwise, and it has no motion to smooth.
    fn end_svp_wait(&self, stream: &crate::mpv::MpvStream) {
        let imp = self.imp();
        if imp.svp_held.get() && !stream.is_playing() {
            return;
        }
        imp.svp_held.set(false);
        self.install_svp(stream);
    }

    /// Asks for `text` to be said over the window as a notification, as an error if `error`.
    fn announce(&self, text: &str, error: bool) {
        self.emit_by_name::<()>("notification-requested", &[&text, &error]);
    }

    /// Calls `callback` with the text of each notification the viewer asks for, and whether it is an error.
    pub fn connect_notification_requested<F: Fn(&Self, &str, bool) + 'static>(&self, callback: F) -> glib::SignalHandlerId {
        self.connect_local("notification-requested", false, move |values| {
            let viewer = values[0].get::<MediaViewer>().expect("viewer argument");
            let text = values[1].get::<String>().unwrap_or_default();
            callback(&viewer, &text, values[2].get().unwrap_or(false));
            None
        })
    }

    /// Writes the SVP script for `stream`'s video at `speed` and has mpv load it, or removes the filter when SVP is off.
    /// Only the SVP settings' plugins and the video's own rate are read. With `speed_changed`, a notification reports the speed
    /// even if SVP stays as it is, and the filter waits for the speed to settle.
    fn apply_svp(&self, stream: &crate::mpv::MpvStream, speed: f64, speed_changed: bool) {
        let imp = self.imp();
        let Some(config) = imp.svp.borrow().clone() else { return };
        // The window says when SVP is turned on or off; here a notification says what it does to the video.
        if !config.enabled {
            self.cancel_svp_timer();
            imp.svp_held.set(false);
            imp.svp_announcement.take();
            if let Err(err) = stream.set_interpolation_filter(crate::mpv::svp::FILTER_LABEL, None) {
                eprintln!("rsimgv: SVP could not be removed: {err}");
            }
            imp.svp_filter.take();
            return;
        }
        let plugins = match crate::mpv::svp::plugins(&config.plugin_directory) {
            Ok(plugins) => plugins,
            Err(err) => {
                eprintln!("rsimgv: SVP plugins could not be loaded: {err}");
                self.announce("SVP plugins could not be loaded", true);
                return;
            }
        };
        let Some(source) = stream.fps() else { return };
        let target = crate::mpv::svp::target_fps(&config.rate, source, speed, stream.display_fps());
        let script = crate::mpv::svp::script(&plugins, source, target, config.nvof);
        let directory = crate::mpv::svp::script_directory();
        let path = directory.join(crate::mpv::svp::script_name(&script));
        if std::fs::read_to_string(&path).ok().as_deref() != Some(script.as_str()) {
            let written = crate::mpv::svp::create_private_directory(&directory)
                .and_then(|()| std::fs::write(&path, &script));
            if let Err(err) = written {
                eprintln!("rsimgv: could not write the SVP script: {err}");
                self.announce("SVP script could not be written", true);
                return;
            }
            println!("rsimgv: SVP script written to {}", path.display());
        }
        let text = format!(
            "SVP: {} -> {} ({:.0}% speed)",
            crate::fs::metadata::format_fps(source),
            crate::fs::metadata::format_fps(target),
            speed * 100.0
        );
        let filter = crate::mpv::svp::filter(&path);
        if imp.svp_filter.borrow().as_deref() == Some(filter.as_str()) {
            if speed_changed {
                self.announce(&text, false);
            }
            return;
        }
        imp.svp_filter.replace(Some(filter));
        imp.svp_announcement.replace(Some(text));
        // A filter held back goes in when the hold ends.
        if imp.svp_held.get() {
            return;
        }
        if speed_changed {
            self.arm_svp_timer(stream, SVP_SPEED_SETTLE);
        } else {
            self.install_svp(stream);
        }
    }

    /// Puts the video's SVP filter in place, and says so in a notification if it is new.
    fn install_svp(&self, stream: &crate::mpv::MpvStream) {
        let imp = self.imp();
        let filter = imp.svp_filter.borrow().clone();
        match stream.set_interpolation_filter(crate::mpv::svp::FILTER_LABEL, filter.as_deref()) {
            Ok(()) => {
                if let Some(text) = imp.svp_announcement.take() {
                    println!("rsimgv: SVP filter set: {}", filter.as_deref().unwrap_or_default());
                    self.announce(&text, false);
                }
            }
            Err(err) => {
                eprintln!("rsimgv: SVP could not be applied: {err}");
                self.announce("SVP could not be applied", true);
            }
        }
    }

    /// Puts the video's SVP filter in place after `delay`, instead of when any earlier call would have.
    fn arm_svp_timer(&self, stream: &crate::mpv::MpvStream, delay: std::time::Duration) {
        self.cancel_svp_timer();
        let (weak_viewer, weak_stream) = (self.downgrade(), stream.downgrade());
        let timer = glib::timeout_add_local_once(delay, move || {
            let (Some(viewer), Some(stream)) = (weak_viewer.upgrade(), weak_stream.upgrade()) else { return };
            // The timer has fired, so there is nothing left to cancel.
            viewer.imp().svp_timer.take();
            viewer.end_svp_wait(&stream);
        });
        self.imp().svp_timer.replace(Some(timer));
    }

    fn cancel_svp_timer(&self) {
        if let Some(timer) = self.imp().svp_timer.take() {
            timer.remove();
        }
    }

    /// Skips the video by `micros`, and shows how far it has got.
    pub fn seek(&self, micros: i64) {
        // While a skip is on its way the video has not moved yet, so the next one goes on from where that one lands.
        let seeking = self.imp().media.borrow().as_ref().is_some_and(|media| media.is_seeking());
        let from = self.imp().seek_landing.get().filter(|_| seeking).map(|(target, _)| target);
        if let Some(target) = self.imp().controls.seek_by(from, micros) {
            let now = std::time::Instant::now();
            self.imp().seek_landing.set(Some((target, now)));
            self.note_change(Trigger::Seek);
            self.peek_controls();
            self.imp().seek_forward.set(micros >= 0);
            self.refresh_overlay();
        }
    }

    /// Goes to 'micros' from the start of the video, and shows how far it has got.
    pub fn seek_to(&self, micros: i64) -> Option<i64> {
        let imp = self.imp();
        // Where the position stands now, counting a skip still on its way as already made: which way the
        // overlay's direction arrow points after the move.
        let seeking = imp.media.borrow().as_ref().is_some_and(|media| media.is_seeking());
        let current = imp
            .seek_landing
            .get()
            .filter(|_| seeking)
            .map(|(target, _)| target)
            .unwrap_or_else(|| imp.media.borrow().as_ref().map_or(0, |media| media.timestamp()));
        let target = imp.controls.seek_to_position(micros)?;
        let now = std::time::Instant::now();
        imp.seek_landing.set(Some((target, now)));
        self.note_change(Trigger::Seek);
        self.peek_controls();
        imp.seek_forward.set(target >= current);
        self.refresh_overlay();
        Some(target)
    }

    /// Brings the video controls up for a moment, so the position slider shows where a skip went.
    fn peek_controls(&self) {
        let imp = self.imp();
        if let Some(source) = imp.controls_peek.take() {
            source.remove();
        }
        let weak = self.downgrade();
        let timer = glib::timeout_add_local_once(SKIP_PEEK, move || {
            let Some(viewer) = weak.upgrade() else { return };
            viewer.imp().controls_peek.take();
            viewer.reveal_near(viewer.imp().pointer.get());
        });
        imp.controls_peek.replace(Some(timer));
        self.reveal_near(imp.pointer.get());
    }

    /// Whether `widget`, such as the one under a click, is the picture or video frame itself, not the controls or anything
    /// else laid over it.
    pub fn is_frame(&self, widget: &gtk::Widget) -> bool {
        let pages = self.imp().pages.upcast_ref::<gtk::Widget>();
        widget == pages || widget.is_ancestor(pages)
    }

    /// Whether the chapter list is open over the video. A press in it reaches the window as well, so it is not a click on the video.
    pub fn chapters_open(&self) -> bool {
        self.imp().controls.is_chapters_open()
    }

    /// Goes to the start of the next chapter, or of the previous one, where there is one to go to; otherwise does nothing.
    pub fn seek_chapter(&self, forward: bool) {
        let imp = self.imp();
        let Some(media) = imp.media.borrow().clone() else { return };
        let chapters = imp.controls.chapters();
        let seeking = media.is_seeking();
        let from = imp.seek_landing.get().filter(|_| seeking).map_or_else(|| media.timestamp(), |(target, _)| target);
        let target = if forward { chapters::next_start(&chapters, from) } else { chapters::previous_start(&chapters, from) };
        if let Some(target) = target {
            self.seek(target - from);
        }
    }

    /// Steps the video by `frames` frames, back when it is negative. Frame seeking needs mpv.
    pub fn frame_seek(&self, frames: i64) {
        if frames == 0 {
            return;
        }
        let media = self.imp().media.borrow().clone();
        let Some(media) = media else { return };
        let Some(stream) = media.downcast_ref::<crate::mpv::MpvStream>() else {
            self.announce("Frame seeking needs a video played by mpv", true);
            return;
        };
        if !stream.step_frames(frames) {
            self.announce("Could not step the video", true);
            return;
        }
        self.imp().seek_forward.set(frames > 0);
        self.note_change(Trigger::Seek);
        self.peek_controls();
        self.refresh_overlay();
    }

    /// Sets the layout of the overlay over the item.
    pub fn set_overlay_layout(&self, layout: Layout) {
        let overlay = self.media_overlay();
        if overlay.has_layout(&layout) {
            return;
        }
        overlay.set_layout(&layout);
        // What an element shows of the file is read only while an element is on.
        self.refresh_status();
        self.refresh_overlay();
        self.sync_overlay_tick();
    }

    /// Whether the overlay has anything to keep up to date: an element that is on, or one being edited.
    fn overlay_active(&self) -> bool {
        self.media_overlay().any_enabled() || super::media_overlay::preview().is_some()
    }

    /// Whether the timer that keeps the overlay up to date should run: there is something to keep up to date, on an item that is
    /// shown, in a viewer that is on screen.
    fn overlay_ticking(&self) -> bool {
        self.overlay_active() && self.is_mapped() && self.shown_path().is_some()
    }

    /// Starts the timer that keeps the overlay up to date while there is something to, and stops it when there is not.
    fn sync_overlay_tick(&self) {
        let imp = self.imp();
        if !self.overlay_ticking() {
            if let Some(tick) = imp.overlay_tick.take() {
                tick.remove();
            }
        } else if imp.overlay_tick.borrow().is_none() {
            let weak = self.downgrade();
            let tick = glib::timeout_add_local(std::time::Duration::from_millis(100), move || {
                let Some(viewer) = weak.upgrade() else { return glib::ControlFlow::Break };
                if !viewer.overlay_ticking() {
                    // Ended on its own, so there is nothing to cancel.
                    viewer.imp().overlay_tick.take();
                    return glib::ControlFlow::Break;
                }
                viewer.refresh_overlay();
                glib::ControlFlow::Continue
            });
            imp.overlay_tick.replace(Some(tick));
        }
    }

    fn media_overlay(&self) -> &MediaOverlay {
        let imp = self.imp();
        imp.media_overlay.get_or_init(|| MediaOverlay::new(&imp.overlay))
    }

    /// The value of each property a template can read, for the item shown. A property the item has no value for is left
    /// out. For a moment after a skip, the position is where the skip went, as the video takes a little while to get
    /// there.
    fn overlay_values(&self) -> std::collections::HashMap<&'static str, String> {
        let imp = self.imp();
        let mut values = std::collections::HashMap::new();
        let Some(path) = self.shown_path() else { return values };
        values.insert("path", path.to_stored());
        if let Some((_, seconds)) = self.slideshow_left() {
            values.insert("countdown", seconds.to_string());
        }
        values.insert("playlist-pos", (imp.index.get() + 1).to_string());
        values.insert("playlist-count", imp.paths.borrow().len().to_string());
        for (name, label) in [
            ("filename", &imp.status_name),
            ("resolution", &imp.status_resolution),
            ("fps", &imp.status_fps),
            ("file-size", &imp.status_size),
        ] {
            values.insert(name, label.label().to_string());
        }
        values.insert(
            "tags",
            imp.status_tags.label().to_string().strip_prefix("Tags: ").unwrap_or_default().to_owned(),
        );
        values.insert(
            "performers",
            imp.status_performers.label().to_string().strip_prefix("Performers: ").unwrap_or_default().to_owned(),
        );
        if let Some(title) = imp.status_title.borrow().as_ref().filter(|title| !title.is_empty()) {
            values.insert("title", title.clone());
        }
        let (views, watched) = self.watch_totals();
        values.insert("views", views.to_string());
        let rating = imp.watch_rating.get().or_else(|| imp.enrichment.borrow().as_ref().and_then(|enriched| enriched.rating));
        values.insert("rating", rating.map_or_else(String::new, rating_text));
        if let Some(rating) = rating {
            values.insert("rating-percent", rating.to_string());
        }
        values.insert("watch-time", format_duration(watched));
        // The history as the widget shows it, each part left out while the settings do not count it, or it is empty.
        let history = imp.history.get();
        let counted = history.enabled && history.show_stats && if imp.media.borrow().is_some() { history.videos } else { history.images };
        if counted {
            let mut parts = Vec::new();
            if views > 0 {
                let text = format!("{} {views} view{}", "\u{1f441}\u{fe0f}", if views == 1 { "" } else { "s" });
                values.insert("history-views", text.clone());
                parts.push(text);
            }
            if watched >= 0.5 {
                let text = format!("{} viewed {}", "\u{23f1}\u{fe0f}", format_duration(watched));
                values.insert("history-time", text.clone());
                parts.push(text);
            }
            if !parts.is_empty() {
                values.insert("history", parts.join("  "));
            }
        }
        if is_favourite(&path) {
            values.insert("favourite", "yes".to_owned());
        }
        // How the item is turned, and for a picture how far it is zoomed.
        let media = imp.media.borrow().clone();
        let orientation = match media.as_ref().map(|media| media.downcast_ref::<crate::mpv::MpvStream>().map(crate::mpv::MpvStream::orientation)) {
            Some(video) => video,
            None if imp.canvas.texture().is_some() => Some(imp.canvas.orientation()),
            None => None,
        };
        if let Some(orientation) = orientation {
            let degrees = orientation.degrees();
            values.insert("rotation", degrees.to_string());
            values.insert("rotation-percent", (u32::from(degrees) * 100 / 360).to_string());
            values.insert("rotation-name", crate::overlay::rotation_name(degrees).to_owned());
            if orientation.is_mirrored() {
                values.insert("mirrored", "yes".to_owned());
            }
        }
        if media.is_none() && imp.canvas.texture().is_some() {
            values.insert("zoom", format!("{:.0}", imp.zoom_scale.get() * 100.0));
        }
        let Some(media) = media else { return values };
        let landing = imp.seek_landing.get().filter(|(_, when)| when.elapsed() < SEEK_SETTLE);
        let position = landing.map_or_else(|| media.timestamp(), |(target, _)| target);
        let duration = media.duration();
        values.insert("state", if media.is_ended() { "Ended" } else if media.is_playing() { "Playing" } else { "Paused" }.to_owned());
        // Skipping shows the way it went, until the video has caught up with it.
        let icon = match (landing.is_some(), imp.seek_forward.get()) {
            (true, true) => "⏭️",
            (true, false) => "⏮️",
            _ if media.is_ended() => "⏮️",
            _ if media.is_playing() => "▶️",
            _ => "⏸️",
        };
        values.insert("state-icon", icon.to_owned());
        // Until the video has loaded, there is nothing of it to tell but that.
        if !media.is_prepared() {
            values.insert("loading", "Loading...".to_owned());
            return values;
        }
        let speed = match media.downcast_ref::<crate::mpv::MpvStream>() {
            Some(stream) => stream.speed(),
            None => Some(1.0),
        };
        let scaled = imp.scale_times.get();
        let factor_speed = speed.unwrap_or(1.0);
        values.insert("time-pos", clock(scaled_time(position, factor_speed, scaled)));
        if duration > 0 {
            values.insert("duration", clock(scaled_time(duration, factor_speed, scaled)));
            let remaining = duration - position.clamp(0, duration);
            values.insert("time-remaining", clock(scaled_time(remaining, factor_speed, scaled)));
            values.insert("percent-pos", format!("{:.0}", fraction(position, duration) * 100.0));
        }
        if let Some(speed) = speed {
            let speed_text = format!("{speed:.2}").trim_end_matches('0').trim_end_matches('.').to_owned();
            if (speed - 1.0).abs() > 1e-6 {
                values.insert("speed-changed", speed_text.clone());
            }
            values.insert("speed-fraction", crate::overlay::speed_fraction(speed));
            values.insert("speed-percent", format!("{:.0}", speed * 100.0));
            values.insert("speed", speed_text);
        }
        let (volume, muted) = imp.controls.audio();
        values.insert("volume", format!("{:.0}", volume * 100.0));
        if !media.has_audio() {
            values.insert("no-audio", "yes".to_owned());
        } else if muted {
            values.insert("mute", "muted".to_owned());
        }
        values
    }

    /// Brings the overlay's elements up or down for the item shown, and writes their text.
    fn refresh_overlay(&self) {
        let imp = self.imp();
        let overlay = self.media_overlay();
        if !self.overlay_active() {
            return;
        }
        if self.shown_path().is_none() {
            overlay.hide_all();
            return;
        }
        self.track_changes();
        let values = self.overlay_values();
        let media = imp.media.borrow().clone();
        let lookup = |name: &str| values.get(name).cloned();
        let remember = imp.remember.get();
        let heat = media.as_ref().map_or_else(Vec::new, |media| self.watch_heat_levels(media.duration() as f64 / MICROS));
        imp.controls.set_heat(&heat);
        overlay.update(&Frame {
            values: &lookup,
            is_video: media.is_some(),
            playing: media.as_ref().is_some_and(|media| media.is_playing()),
            fullscreen: imp.fullscreen.get(),
            volume_fraction: if imp.controls.audio().1 { 0.0 } else { imp.controls.audio().0 },
            app_volume_fraction: imp.app_volume.get(),
            video_volume_tracked: remember.enabled && remember.volume,
            has_audio: media.as_ref().is_none_or(|media| media.has_audio()),
            since_change: imp.changed_at.get().map(|when| when.map(|when| when.elapsed())),
            countdown: self.slideshow_left().map(|(left, _)| left),
        });
    }

    /// How much each equal part of the video shown has been watched, from 0 to 100, counting this visit as well as the
    /// history. A part's heat is 1 once it has been watched at all, and grows by `heatmap_per_play` for each time it is
    /// watched through, at whatever speed.
    /// The most heat is `HEAT_MAX`, which takes many plays through, and the controls colour it by band.
    fn watch_heat_levels(&self, duration_seconds: f64) -> Vec<u8> {
        use crate::storage::watch_history::{heat_part_seconds, heat_parts};
        let imp = self.imp();
        let stored = imp.watch_heat_stored.borrow();
        let session = imp.watch_heat.borrow();
        let settings = imp.history.get();
        if duration_seconds <= 0.0 || !(settings.enabled && settings.videos && settings.heatmap) {
            return Vec::new();
        }
        // Time kept for parts of another length, as for a video whose length has changed, cannot be told apart by part.
        let part_seconds = heat_part_seconds(duration_seconds);
        let stored = if (stored.0 - part_seconds).abs() < 1e-6 { stored.1.as_slice() } else { &[] };
        let session = if (session.part_seconds() - part_seconds).abs() < 1e-6 { session.seconds(settings.heatmap_min_watched()) } else { Vec::new() };
        if stored.iter().chain(&session).all(|&seconds| seconds <= 0.0) {
            return Vec::new();
        }
        (0..heat_parts(duration_seconds))
            .map(|index| {
                let seconds = stored.get(index).unwrap_or(&0.0) + session.get(index).unwrap_or(&0.0);
                if seconds <= 0.0 {
                    return 0;
                }
                // The last part may be shorter than the rest, and is watched through in less time.
                let length = (duration_seconds - index as f64 * part_seconds).min(part_seconds);
                (1.0 + seconds / length * f64::from(settings.heatmap_per_play)).round().clamp(1.0, HEAT_MAX) as u8
            })
            .collect()
    }

    /// Notes that `trigger`'s change just happened, for the elements that come up after it.
    fn note_change(&self, trigger: Trigger) {
        let imp = self.imp();
        let mut changed = imp.changed_at.get();
        changed[trigger as usize] = Some(std::time::Instant::now());
        imp.changed_at.set(changed);
    }

    /// Looks for a change in the volume, speed, rotation or zoom since the last look, which brings up the displays of them.
    /// The first look at an item only notes where each stands, so what a file's settings put there is not a change.
    fn track_changes(&self) {
        let imp = self.imp();
        let media = imp.media.borrow().clone();
        let stream = media.as_ref().and_then(|media| media.downcast_ref::<crate::mpv::MpvStream>().cloned());
        let orientation = match (&stream, &media) {
            (Some(stream), _) => Some(stream.orientation()),
            (None, None) if imp.canvas.texture().is_some() => Some(imp.canvas.orientation()),
            _ => None,
        };
        let audio = imp.controls.audio();
        let current = [
            (Trigger::Volume, media.as_ref().map(|_| if audio.1 { -1.0 } else { audio.0 })),
            (Trigger::Speed, stream.as_ref().and_then(crate::mpv::MpvStream::speed)),
            (Trigger::Rotation, orientation.map(|orientation| f64::from(orientation.degrees()) + if orientation.is_mirrored() { 1000.0 } else { 0.0 })),
            (Trigger::Zoom, (media.is_none() && imp.canvas.texture().is_some()).then(|| imp.zoom_scale.get())),
        ];
        let settling = imp.zoom_settles.get().is_some_and(|until| std::time::Instant::now() < until);
        let mut watched = imp.watched.get();
        for (trigger, value) in current {
            let seen = &mut watched[trigger as usize];
            match (*seen, value) {
                (_, None) => *seen = None,
                (None, Some(value)) => *seen = Some(value),
                (Some(before), Some(value)) if (before - value).abs() > 1e-6 => {
                    *seen = Some(value);
                    if !(trigger == Trigger::Zoom && settling) {
                        self.note_change(trigger);
                    }
                }
                _ => {}
            }
        }
        imp.watched.set(watched);
    }

    /// Takes the overlay's elements down, as the item they showed is gone.
    fn hide_overlay(&self) {
        let imp = self.imp();
        imp.seek_landing.take();
        imp.changed_at.set([None; TRIGGERS]);
        imp.watched.set([None; TRIGGERS]);
        if let Some(overlay) = imp.media_overlay.get() {
            overlay.hide_all();
        }
    }

    /// Places the video controls by the layout instead of at the bottom, and lets them be dragged when it is unlocked:
    /// pressing in the middle moves them, and pressing at the left or right edge changes their width.
    fn setup_controls_placement(&self) {
        let imp = self.imp();
        let weak = self.downgrade();
        imp.overlay.connect_get_child_position({
            let weak = weak.clone();
            move |_, widget| {
                let viewer = weak.upgrade()?;
                if widget != viewer.imp().controls_revealer.upcast_ref::<gtk::Widget>() {
                    return None;
                }
                let (x, y, width, height) = viewer.controls_rect()?;
                Some(gdk::Rectangle::new(x as i32, y as i32, width.ceil() as i32, height.ceil() as i32))
            }
        });

        let drag = gtk::GestureDrag::new();
        drag.set_propagation_phase(gtk::PropagationPhase::Capture);
        drag.connect_drag_begin({
            let weak = weak.clone();
            move |gesture, x, _| {
                let Some(viewer) = weak.upgrade() else { return };
                let imp = viewer.imp();
                let layout = imp.controls_layout.get();
                if layout.locked {
                    return;
                }
                let width = f64::from(imp.controls_revealer.width());
                let mode = if x < CONTROLS_GRAB {
                    ControlsDrag::ResizeLeft
                } else if x > width - CONTROLS_GRAB {
                    ControlsDrag::ResizeRight
                } else {
                    ControlsDrag::Move
                };
                imp.controls_drag.set(Some((mode, layout, width)));
                // The controls are only moved while they are unlocked, so their buttons do not get the press.
                gesture.set_state(gtk::EventSequenceState::Claimed);
            }
        });
        drag.connect_drag_update({
            let weak = weak.clone();
            move |_, dx, dy| {
                let Some(viewer) = weak.upgrade() else { return };
                let imp = viewer.imp();
                let Some((mode, start, start_width)) = imp.controls_drag.get() else { return };
                let (frame_width, frame_height) = (f64::from(imp.overlay.width()).max(1.0), f64::from(imp.overlay.height()).max(1.0));
                let mut layout = start;
                match mode {
                    ControlsDrag::Move => {
                        layout.x = (start.x + dx / frame_width).clamp(0.0, 1.0);
                        layout.y = (start.y + dy / frame_height).clamp(0.0, 1.0);
                    }
                    ControlsDrag::ResizeLeft | ControlsDrag::ResizeRight => {
                        // The controls grow around their centre, so the edge moves half as far as the width changes.
                        let grow = if matches!(mode, ControlsDrag::ResizeRight) { 2.0 * dx } else { -2.0 * dx };
                        // No narrower than the content needs, when the frame has room for that; `controls_width` keeps it so.
                        let (minimum, _, _, _) = imp.controls.measure(gtk::Orientation::Horizontal, -1);
                        let room = (frame_width - 2.0 * CONTROLS_EDGE).max(1.0);
                        let floor_share = if f64::from(minimum) <= room { (f64::from(minimum) / frame_width).max(CONTROLS_MIN_WIDTH) } else { CONTROLS_MIN_WIDTH };
                        layout.width = ((start_width + grow) / frame_width).clamp(floor_share, 1.0);
                    }
                }
                imp.controls_layout.set(layout);
                imp.overlay.queue_resize();
            }
        });
        drag.connect_drag_end({
            let weak = weak.clone();
            move |_, _, _| {
                let Some(viewer) = weak.upgrade() else { return };
                if viewer.imp().controls_drag.take().is_some() {
                    let layout = viewer.imp().controls_layout.get();
                    viewer.emit_by_name::<()>("controls-layout-changed", &[&layout.x, &layout.y, &layout.width]);
                }
            }
        });
        imp.controls_revealer.add_controller(drag);

        // While unlocked, the pointer shows what a press would do.
        let motion = gtk::EventControllerMotion::new();
        motion.connect_motion({
            let weak = weak.clone();
            move |_, x, _| {
                let Some(viewer) = weak.upgrade() else { return };
                let imp = viewer.imp();
                let cursor = if imp.controls_layout.get().locked {
                    None
                } else if x < CONTROLS_GRAB || x > f64::from(imp.controls_revealer.width()) - CONTROLS_GRAB {
                    Some("ew-resize")
                } else {
                    Some("move")
                };
                imp.controls_revealer.set_cursor_from_name(cursor);
            }
        });
        imp.controls_revealer.add_controller(motion);
    }

    /// Sets where the video controls sit and whether they can be dragged.
    pub fn set_controls_layout(&self, layout: ControlsLayout) {
        let imp = self.imp();
        if imp.controls_layout.get() == layout {
            return;
        }
        imp.controls_layout.set(layout);
        if layout.locked {
            imp.controls.remove_css_class("controls-unlocked");
        } else {
            imp.controls.add_css_class("controls-unlocked");
        }
        imp.controls_revealer.set_cursor_from_name(None);
        imp.overlay.queue_resize();
        self.reveal_near(imp.pointer.get());
    }

    /// Calls `callback` with the centre and width of the video controls, as shares of the frame, when dragging them ends.
    pub fn connect_controls_layout_changed<F: Fn(&Self, f64, f64, f64) + 'static>(&self, callback: F) -> glib::SignalHandlerId {
        self.connect_local("controls-layout-changed", false, move |values| {
            let viewer = values[0].get::<MediaViewer>().expect("viewer argument");
            callback(&viewer, values[1].get().unwrap_or(0.5), values[2].get().unwrap_or(0.92), values[3].get().unwrap_or(0.0));
            None
        })
    }

    /// The left, top, width and height of the video controls in the frame that holds them, or `None` while it has no
    /// size yet.
    fn controls_rect(&self) -> Option<(f64, f64, f64, f64)> {
        let imp = self.imp();
        let frame = (f64::from(imp.overlay.width()), f64::from(imp.overlay.height()));
        if frame.0 <= 0.0 || frame.1 <= 0.0 {
            return None;
        }
        let layout = imp.controls_layout.get();
        let (minimum, natural, _, _) = imp.controls.measure(gtk::Orientation::Horizontal, -1);
        let width = controls_width(frame.0, f64::from(minimum), f64::from(natural), &layout);
        // Measuring for a width below the minimum GTK warns about and clamps to the minimum anyway, so ask at the
        // minimum when the frame itself is narrower than the controls need.
        let height_width = width.max(f64::from(minimum)).ceil() as i32;
        let (_, height, _, _) = imp.controls.measure(gtk::Orientation::Vertical, height_width);
        let height = f64::from(height);
        let (x, y) = controls_origin(frame, (width, height), &layout);
        Some((x, y, width, height))
    }

    /// Whether the pointer at `(x, y)` in the viewer is near enough to the video controls to bring them up.
    fn near_controls(&self, x: f64, y: f64) -> bool {
        let Some((left, top, width, height)) = self.controls_rect() else { return false };
        let Some(point) = self.compute_point(&*self.imp().overlay, &gtk::graphene::Point::new(x as f32, y as f32)) else { return false };
        let (x, y) = (f64::from(point.x()), f64::from(point.y()));
        x > left - CONTROLS_REVEAL_MARGIN && x < left + width + CONTROLS_REVEAL_MARGIN && y > top - CONTROLS_REVEAL_MARGIN && y < top + height + CONTROLS_REVEAL_MARGIN
    }

    /// Calls `callback` with the path of each item the viewer shows, when it changes to it.
    pub fn connect_item_changed<F: Fn(&Self, &Location) + 'static>(&self, callback: F) -> glib::SignalHandlerId {
        self.connect_local("item-changed", false, move |values| {
            let viewer = values[0].get::<MediaViewer>().expect("viewer argument");
            let path = values[1].get::<String>().expect("path argument");
            callback(&viewer, &Location::from_stored(&path));
            None
        })
    }

    /// The item shown, at its own size: the picture, or the video's current frame, captured by mpv when it plays
    /// the video. `None` when nothing is shown, or a video has no frame yet.
    pub fn screenshot(&self) -> Option<gdk::Texture> {
        let imp = self.imp();
        let Some(media) = imp.media.borrow().clone() else { return imp.canvas.texture() };
        if let Some(stream) = media.downcast_ref::<crate::mpv::MpvStream>() {
            return Self::captured_from(stream, false);
        }
        self.frame_texture(&media)
    }

    /// The item shown whole, at its own size, with none of the viewer's filters applied: for a picture, the
    /// picture as the file has it, which is what `screenshot` already gives; for a video, the frame as it is
    /// decoded and turned upright, without the framing crop, aspect, turn, zoom, interpolation or backdrop
    /// filters. `None` when nothing is shown, or a video has no frame yet.
    pub fn screenshot_full(&self) -> Option<gdk::Texture> {
        let imp = self.imp();
        let Some(media) = imp.media.borrow().clone() else { return imp.canvas.texture() };
        if let Some(stream) = media.downcast_ref::<crate::mpv::MpvStream>() {
            return Self::captured_from(stream, true);
        }
        self.frame_texture(&media)
    }

    /// Waits for mpv to capture the stream's current frame, whole (`full`) or as shown. The capture is asked
    /// for without waiting and waited for in a nested loop instead, so the events it waits behind (a seek
    /// landing, the frame after it) keep being read while it is outstanding: waiting on the player outright
    /// here froze the whole application after a seek, as the player could not finish the capture until this
    /// thread had read those events and let the frame be rendered.
    fn captured_from(stream: &crate::mpv::MpvStream, full: bool) -> Option<gdk::Texture> {
        let loop_ = glib::MainLoop::new(None, false);
        let captured = std::rc::Rc::new(RefCell::new(None::<Option<gdk::Texture>>));
        let timeout_loop = loop_.clone();
        let timeout = glib::timeout_add_local_once(SCREENSHOT_WAIT, move || {
            timeout_loop.quit();
        });
        let (done_loop, done) = (loop_.clone(), captured.clone());
        let answer = move |texture| {
            *done.borrow_mut() = Some(texture);
            done_loop.quit();
        };
        if full {
            stream.screenshot_full_async(answer);
        } else {
            stream.screenshot_async(answer);
        }
        if captured.borrow().is_none() {
            // Let go of the GIL while waiting, if this thread holds it (a plugin asking over the
            // idle pump does): the player's VapourSynth filter runs Python in this same interpreter,
            // and a seek landing can need it at once, so holding it here would leave the seek -- and
            // this capture behind it -- waiting on this thread itself.
            #[cfg(feature = "python")]
            if pyo3::Python::try_attach(|py| py.detach(|| loop_.run())).is_none() {
                loop_.run();
            }
            #[cfg(not(feature = "python"))]
            loop_.run();
        }
        unsafe { glib::ffi::g_source_remove(timeout.as_raw()) };
        let texture = captured.borrow_mut().take().flatten();
        texture
    }

    /// A frame of a stream mpv is not playing, at its own size. Any other frame than a texture is drawn at
    /// its own size and rendered to a texture by the window's renderer.
    fn frame_texture(&self, media: &gtk::MediaStream) -> Option<gdk::Texture> {
        let frame = media.current_image();
        if let Ok(texture) = frame.clone().downcast::<gdk::Texture>() {
            return Some(texture);
        }
        let (width, height) = (frame.intrinsic_width(), frame.intrinsic_height());
        if width <= 0 || height <= 0 {
            return None;
        }
        let snapshot = gtk::Snapshot::new();
        frame.snapshot(&snapshot, f64::from(width), f64::from(height));
        let node = snapshot.to_node()?;
        let renderer = self.native()?.renderer()?;
        Some(renderer.render_texture(node, Some(&gtk::graphene::Rect::new(0.0, 0.0, width as f32, height as f32))))
    }

    /// The video shown at its own size, turned upright and before any crop, if it is known.
    pub fn video_source_size(&self) -> Option<(i32, i32)> {
        let media = self.imp().media.borrow().clone()?;
        media.downcast_ref::<crate::mpv::MpvStream>()?.source_size()
    }

    /// Crops the video shown to exactly `rect`, holding the crop so it is not looked for again, and keeps
    /// it with the file as a dragged crop is kept. `false` when no video played by mpv is shown.
    pub fn set_crop_bounds(&self, rect: CropRect) -> bool {
        let imp = self.imp();
        let Some(stream) = imp.media.borrow().as_ref().and_then(|media| media.downcast_ref::<crate::mpv::MpvStream>()).cloned() else {
            return false;
        };
        stream.begin_crop_preview(rect);
        stream.lock_crop(Some(rect));
        // A crop set exactly is exact, so the standard shape is let go, as a dragged crop lets it go.
        let _ = crate::settings::app_settings().set_string("video.crop.ratio", "auto");
        self.save_crop_lock(Some(rect), true);
        self.announce("Crop set", false);
        true
    }

    /// Captures the video shown at each of `timestamps` (microseconds from its start), on a temporary
    /// stream through this window's preview player, so the video in the viewer is not seeked, paused or
    /// otherwise disturbed. Each frame is the whole frame as decoded and turned upright, with none of
    /// the viewer's filters applied, and the position it is at; a timestamp past the end captures the
    /// last frame. A timestamp whose frame cannot be captured in time gives `None` in its place, as does
    /// every timestamp when the temporary stream's file never loads. `None` when no video played by mpv
    /// is shown, or its temporary stream cannot be made.
    pub fn screenshots_at(&self, timestamps: &[i64]) -> Option<Vec<Option<(gdk::Texture, Option<i64>)>>> {
        let imp = self.imp();
        let viewer = imp
            .media
            .borrow()
            .as_ref()
            .and_then(|media| media.downcast_ref::<crate::mpv::MpvStream>())
            .cloned()?;
        let path = viewer.path();
        if path.as_os_str().is_empty() {
            return None;
        }
        let preview = match self.root().map(|root| root.upcast::<glib::Object>()) {
            Some(owner) => crate::mpv::MpvStream::for_preview_in(&owner, &path, &imp.mpv_options.borrow()),
            None => crate::mpv::MpvStream::for_preview(&path, &imp.mpv_options.borrow()),
        }?;
        let state = Rc::new(RefCell::new(TimestampCaptures {
            stream: Some(preview),
            timestamps: timestamps.to_vec(),
            index: 0,
            results: Vec::new(),
            generation: 0,
            started: false,
            finished: false,
            asked_at: std::time::Instant::now(),
            timer: None,
            poll_timer: None,
        }));
        let loop_ = glib::MainLoop::new(None, false);
        let overall_loop = loop_.clone();
        let overall = glib::timeout_add_local_once(TIMESTAMP_ALL_WAIT, move || {
            overall_loop.quit();
        });
        // Until the temporary stream has loaded its file, ask again shortly whether it has; a file that
        // never loads ends the captures at TIMESTAMP_LOAD_WAIT instead of waiting for a first frame.
        let (poll_state, poll_loop) = (Rc::downgrade(&state), loop_.clone());
        let poll = glib::timeout_add_local(std::time::Duration::from_millis(100), move || {
            let Some(state) = poll_state.upgrade() else { return glib::ControlFlow::Break };
            let (started, elapsed) = {
                let state = state.borrow();
                (state.started, state.asked_at.elapsed())
            };
            if started {
                state.borrow_mut().poll_timer.take();
                return glib::ControlFlow::Break;
            }
            if elapsed >= TIMESTAMP_LOAD_WAIT {
                state.borrow_mut().poll_timer.take();
                poll_loop.quit();
                return glib::ControlFlow::Break;
            }
            timestamp_next(&state, &poll_loop);
            if state.borrow().started {
                state.borrow_mut().poll_timer.take();
                glib::ControlFlow::Break
            } else {
                glib::ControlFlow::Continue
            }
        });
        state.borrow_mut().poll_timer = Some(poll);
        // Wait in a nested loop, as capturing one frame does, so the temporary stream's events (its file
        // loading, its seeks landing) keep being read while the captures are outstanding.
        #[cfg(feature = "python")]
        if pyo3::Python::try_attach(|py| py.detach(|| loop_.run())).is_none() {
            loop_.run();
        }
        #[cfg(not(feature = "python"))]
        loop_.run();
        unsafe { glib::ffi::g_source_remove(overall.as_raw()) };
        let (stream, mut results) = {
            let mut state = state.borrow_mut();
            state.finished = true;
            state.generation += 1;
            state.take_timer();
            if let Some(timer) = state.poll_timer.take() {
                timer.remove();
            }
            (state.stream.take(), std::mem::take(&mut state.results))
        };
        if let Some(stream) = stream {
            stream.stop();
        }
        results.resize_with(timestamps.len(), || None);
        Some(results)
    }

    /// Whether the item shown is a video.
    pub fn shows_video(&self) -> bool {
        self.imp().media.borrow().is_some()
    }

    /// The item shown: its path, its size, and for a video, its playback. `None` when nothing is shown.
    pub fn shown_item(&self) -> Option<ShownItem> {
        let imp = self.imp();
        let path = imp.paths.borrow().get(imp.index.get()).cloned()?;
        let media = imp.media.borrow().clone();
        let Some(media) = media else {
            // A picture is drawn at its own size, so its texture is that size.
            let texture = imp.canvas.texture()?;
            let orientation = imp.canvas.orientation();
            let state = ViewState {
                playing: None,
                volume: None,
                muted: None,
                repeat: imp.repeat.get(),
                slideshow: imp.auto_advance.get(),
                rotation: orientation.degrees(),
                mirrored: orientation.is_mirrored(),
                zoom: None,
                fit: imp.canvas.fit().map(Fit::name),
                scale: Some(imp.canvas.scale()),
            };
            return Some(ShownItem { path, width: texture.width(), height: texture.height(), playback: None, state });
        };
        let duration = media.duration();
        let mpv = media.downcast_ref::<crate::mpv::MpvStream>();
        let playback = Playback {
            position: media.timestamp() as f64 / MICROS,
            duration: (duration > 0).then(|| duration as f64 / MICROS),
            fps: mpv.and_then(|stream| stream.fps()),
            // GTK's own backend always plays at normal speed.
            speed: match mpv {
                Some(stream) => stream.speed(),
                None => Some(1.0),
            },
        };
        let orientation = mpv.map(crate::mpv::MpvStream::orientation).unwrap_or_default();
        let (volume, muted) = imp.controls.audio();
        let state = ViewState {
            playing: Some(media.is_playing()),
            volume: Some(volume * 100.0),
            muted: Some(muted),
            repeat: imp.repeat.get(),
            slideshow: imp.auto_advance.get(),
            rotation: orientation.degrees(),
            mirrored: orientation.is_mirrored(),
            zoom: mpv.map(|stream| stream.zoom().level),
            fit: None,
            scale: None,
        };
        Some(ShownItem {
            path,
            width: media.intrinsic_width(),
            height: media.intrinsic_height(),
            playback: Some(playback),
            state,
        })
    }

    fn request_back(&self) {
        self.emit_by_name::<()>("back-requested", &[]);
    }

    /// Sets what is counted in the viewing history, and whether its totals are shown.
    /// The item shown starts or stops being tracked at once if the change turns that on or off for it: time already
    /// watched is saved when tracking stops, and counting starts from now when it starts.
    pub fn set_history(&self, history: HistorySettings) {
        let imp = self.imp();
        let before = imp.history.replace(history);
        let video = imp.media.borrow().is_some();
        let tracked = |settings: HistorySettings| settings.enabled && if video { settings.videos } else { settings.images };
        match (tracked(before), tracked(history)) {
            (true, false) => self.finish_watch_session(),
            (false, true) => self.begin_watch_session(),
            _ => {}
        }
        self.refresh_watch_stats();
        // The heatmap on the position slider and the overlay's history follow what is tracked.
        self.refresh_overlay();
    }

    /// Asks that the next load start its video from the beginning, ignoring the position saved for it.
    pub fn set_ignore_saved_position(&self, ignore: bool) {
        self.imp().ignore_saved_position.set(ignore);
    }

    /// Reads what the history already holds for the item that is about to be shown, whose settings are `settings`. The
    /// content hash in those settings is the file's key in the history.
    fn prepare_watch(&self, settings: Option<&FileSettings>) {
        let imp = self.imp();
        let hash = settings.and_then(FileSettings::hash).map(str::to_owned);
        let stored = hash
            .as_deref()
            .and_then(|hash| WatchHistory::shared()?.entry(hash).ok().flatten())
            .map_or((0, 0.0), |entry| (entry.views, entry.watched_seconds));
        let rating = hash.as_deref().and_then(|hash| WatchHistory::shared()?.rating(hash).ok().flatten());
        imp.watch_hash.replace(hash);
        imp.watch_rating.set(rating);
        imp.watch_stored.set(stored);
        imp.watch_session.set(WatchSession::default());
        imp.watch_heat.take();
        let stored_heat = imp.watch_hash.borrow().as_deref().and_then(|hash| WatchHistory::shared()?.heat(hash).ok()).unwrap_or_default();
        imp.watch_heat_stored.replace(stored_heat);
        imp.watch_shown.set((u64::MAX, u64::MAX, false, u8::MAX));
        self.refresh_watch_stats();
    }

    /// Forgets what the item shown has recorded of its viewing, if its history was just removed from the history, so that
    /// it is not saved again, and shows the heat it no longer has.
    pub fn forget_watch(&self, hashes: &[String]) {
        let imp = self.imp();
        if !imp.watch_hash.borrow().as_ref().is_some_and(|hash| hashes.contains(hash)) {
            return;
        }
        imp.watch_session.set(WatchSession::default());
        imp.watch_heat.take();
        imp.watch_heat_stored.take();
        imp.watch_stored.set((0, 0.0));
        self.refresh_watch_stats();
        self.refresh_overlay();
    }

    /// Stops the watch timer while edit mode is on, keeping the time watched so far for when it ends.
    fn pause_watch_session(&self) {
        if let Some(source) = self.imp().watch_timer.take() {
            source.remove();
        }
        self.imp().watch_last_tick.set(None);
    }

    /// Starts the in-app timer that counts how long the item shown is watched. It counts a picture while it is on
    /// screen, and a video only while it is playing. The time is the application's own, so a video played faster or
    /// slower adds the time actually spent watching it, not the part of it that went by.
    fn begin_watch_session(&self) {
        let imp = self.imp();
        if imp.suspended.get() || imp.edit_mode.get() {
            return;
        }
        let settings = imp.history.get();
        let video = imp.media.borrow().is_some();
        let wanted = settings.enabled && (if video { settings.videos } else { settings.images });
        if !wanted || imp.watch_hash.borrow().is_none() || imp.watch_timer.borrow().is_some() {
            return;
        }
        // A video starts from the place it is at, so the part before the first tick is not mistaken for a seek.
        if let Some(media) = imp.media.borrow().as_ref() {
            let mut session = imp.watch_session.get();
            session.last_position = Some(media.timestamp() as f64 / MICROS);
            imp.watch_session.set(session);
        }
        imp.watch_last_tick.set(Some(std::time::Instant::now()));
        let weak = self.downgrade();
        let source = glib::timeout_add_local(WATCH_TICK, move || {
            let Some(viewer) = weak.upgrade() else { return glib::ControlFlow::Break };
            if viewer.imp().watch_hash.borrow().is_none() {
                viewer.imp().watch_timer.take();
                return glib::ControlFlow::Break;
            }
            viewer.tick_watch();
            glib::ControlFlow::Continue
        });
        imp.watch_timer.replace(Some(source));
    }

    /// Adds the time since the last tick to the item's watch session, if it was being watched, and marks it as viewed
    /// once it has been watched long enough or far enough.
    fn tick_watch(&self) {
        let imp = self.imp();
        if imp.edit_mode.get() {
            return;
        }
        let now = std::time::Instant::now();
        let Some(last) = imp.watch_last_tick.replace(Some(now)) else { return };
        let delta = now.saturating_duration_since(last).as_secs_f64().min(WATCH_TICK_MAX);
        let settings = imp.history.get();
        if !settings.enabled {
            return;
        }
        let mut session = imp.watch_session.get();
        let media = imp.media.borrow().clone();
        match &media {
            Some(media) => {
                if !settings.videos {
                    return;
                }
                let position = media.timestamp() as f64 / MICROS;
                let playing = media.is_playing();
                // A paused video only counts while the window has focus, so one left open behind other windows does
                // not keep adding time.
                let duration = media.duration() as f64 / MICROS;
                if !playing && settings.count_paused && self.window_has_focus() {
                    // Time with the video paused counts towards the total, but heats no part of it.
                    session.seconds += delta;
                }
                if playing {
                    session.seconds += delta;
                    session.playing_seconds += delta;
                    // The heat is the video time played, not the time spent, so slow motion heats a part no faster than
                    // normal speed. It goes to the parts the tick played through; after a seek, to where the video is now.
                    let step = session.last_position.map(|last| position - last).filter(|step| *step > 0.0 && *step <= WATCH_MEDIA_STEP_MAX);
                    if settings.heatmap {
                        match (session.last_position, step) {
                            (Some(last), Some(step)) => imp.watch_heat.borrow_mut().add(duration, last, position, step),
                            _ => {
                                let speed = media.downcast_ref::<crate::mpv::MpvStream>().and_then(|stream| stream.speed()).unwrap_or(1.0);
                                imp.watch_heat.borrow_mut().add(duration, position, position, delta * speed);
                            }
                        }
                    }
                    // Only the part that played counts, not a jump made by seeking.
                    if let Some(last) = session.last_position {
                        let step = position - last;
                        if step > 0.0 && step <= WATCH_MEDIA_STEP_MAX {
                            session.media_seconds += step;
                        }
                    }
                    if !session.counted {
                        let percent = f64::from(settings.video_percent.clamp(1, 100));
                        let by_percent = duration > 0.0 && session.media_seconds >= duration * percent / 100.0;
                        let by_seconds = session.playing_seconds >= f64::from(settings.video_seconds.max(0));
                        // A short clip can count by either measure, so a long video is not the only one that does.
                        if by_percent || by_seconds {
                            session.counted = true;
                        }
                    }
                }
                // A seek made while paused is not watched either, so it becomes the new starting place.
                session.last_position = Some(position);
            }
            None => {
                if !settings.images {
                    return;
                }
                session.seconds += delta;
                if !session.counted && session.seconds >= f64::from(settings.image_seconds.max(0)) {
                    session.counted = true;
                }
            }
        }
        imp.watch_session.set(session);
        self.refresh_watch_stats();
    }

    /// Whether the window the viewer is in is the one with focus.
    fn window_has_focus(&self) -> bool {
        self.root().and_downcast::<gtk::Window>().is_some_and(|window| window.is_active())
    }

    /// Marks the item shown as viewed, as a video that has reached its end is, whatever part of it was watched.
    fn count_watch_view(&self) {
        let imp = self.imp();
        let settings = imp.history.get();
        if !settings.enabled || !settings.videos {
            return;
        }
        let mut session = imp.watch_session.get();
        session.counted = true;
        imp.watch_session.set(session);
    }

    /// Saves this visit to the history: one more view if it counted, and the time spent watching. Called when the item
    /// is left, and when a video ends.
    fn finish_watch_session(&self) {
        if let Some(source) = self.imp().watch_timer.take() {
            source.remove();
        }
        let imp = self.imp();
        let session = imp.watch_session.replace(WatchSession::default());
        let heat = imp.watch_heat.take();
        let heat_seconds = heat.seconds(imp.history.get().heatmap_min_watched());
        imp.watch_last_tick.set(None);
        if session.seconds < 0.5 && !session.counted {
            return;
        }
        let Some(hash) = imp.watch_hash.borrow().clone() else { return };
        let Some(path) = self.shown_path() else { return };
        let Some(history) = WatchHistory::shared() else { return };
        if let Err(err) = history.record(&hash, &path, session.counted, session.seconds) {
            eprintln!("rsimgv: could not save the viewing history: {err}");
            return;
        }
        if heat_seconds.iter().any(|&seconds| seconds > 0.0) {
            if let Err(err) = history.record_heat(&hash, heat.part_seconds(), &heat_seconds) {
                eprintln!("rsimgv: could not save the parts of the video watched: {err}");
            }
        }
        imp.watch_heat_stored.replace(history.heat(&hash).unwrap_or_default());
        if let Ok(Some(entry)) = history.entry(&hash) {
            imp.watch_stored.set((entry.views, entry.watched_seconds));
        }
        // Plugins that keep the history somewhere else, such as on a server, are told.
        crate::plugins::queue_event("history.changed", crate::services::remote::history_value(&path.to_stored(), &hash));
        self.refresh_watch_stats();
    }

    /// Rates the item shown, from 1 to 100, or takes its rating away with `None`. The viewing history is told to plugins.
    pub fn set_rating(&self, rating: Option<u8>) {
        let imp = self.imp();
        let Some(hash) = imp.watch_hash.borrow().clone() else {
            self.announce("This item cannot be rated", true);
            return;
        };
        let Some(path) = self.shown_path() else { return };
        let Some(history) = WatchHistory::shared() else {
            self.announce("The viewing history is off", true);
            return;
        };
        if let Err(err) = history.set_rating(&hash, rating) {
            self.announce(&format!("Could not save the rating: {err}"), true);
            return;
        }
        imp.watch_rating.set(rating);
        self.announce(&rating.map_or_else(|| "Rating removed".to_owned(), |rating| format!("Rated {}", rating_text(rating))), false);
        crate::plugins::queue_event("history.changed", crate::services::remote::history_value(&path.to_stored(), &hash));
        self.refresh_watch_stats();
        self.refresh_status();
    }

    /// The views and watched time for the item shown: what the history holds, plus this visit.
    fn watch_totals(&self) -> (u64, f64) {
        let imp = self.imp();
        let (stored_views, stored_seconds) = imp.watch_stored.get();
        let session = imp.watch_session.get();
        (stored_views + u64::from(session.counted), stored_seconds + session.seconds)
    }

    /// Shows the views and time watched for the item shown, from the history plus this visit, when the settings ask for
    /// them.
    fn refresh_watch_stats(&self) {
        let imp = self.imp();
        let (mut views, mut seconds) = self.watch_totals();
        let show = imp.history.get().show_stats;
        // What another system holds fills in only where rsimgv holds nothing of its own.
        let enriched = imp.enrichment.borrow();
        if views == 0 && seconds < 0.5 {
            if let Some(enriched) = enriched.as_ref() {
                views = enriched.views;
                seconds = enriched.watched_seconds;
            }
        }
        let rating = imp.watch_rating.get().or_else(|| enriched.as_ref().and_then(|enriched| enriched.rating));
        let signature = (views, seconds.floor() as u64, show, rating.unwrap_or(0));
        if imp.watch_shown.get() == signature {
            return;
        }
        imp.watch_shown.set(signature);
        let mut parts = Vec::new();
        // A rating is shown whenever the item has one, since it is the user's own mark and not a count.
        if let Some(rating) = rating {
            parts.push(rating_text(rating));
        }
        if show {
            if views > 0 {
                parts.push(format!("{views} view{}", if views == 1 { "" } else { "s" }));
            }
            if seconds >= 0.5 {
                parts.push(format!("{} watched", format_duration(seconds)));
            }
        }
        let text = parts.join(" · ");
        imp.status_views.set_label(&text);
        imp.status_views.set_visible(!text.is_empty());
    }

    /// Sets whether the status bar under the item is shown.
    pub fn set_status_bar(&self, shown: bool) {
        let imp = self.imp();
        imp.status_shown.set(shown);
        imp.status_bar.set_visible(shown);
        self.refresh_status();
    }

    /// Sets whether playback times are shown as the time they take at the playback speed.
    pub fn set_time_scaling(&self, scaled: bool) {
        self.imp().scale_times.set(scaled);
        self.imp().controls.set_time_scaling(scaled);
        self.refresh_overlay();
    }

    /// Puts the status bar under the item. In fullscreen it is left out, as the overlay's status element is there
    /// in its place.
    fn place_status_bar(&self) {
        let imp = self.imp();
        let bar: &gtk::Box = &imp.status_bar;
        if bar.parent().is_some() {
            bar.unparent();
        }
        if imp.fullscreen.get() {
            return;
        }
        // Beside a thumbnail bar at the left or right, the status bar shrinks to the picture, as it does beside
        // the playlist.
        let beside = imp.bar_shown.get()
            && !imp.bar_overlay.get()
            && matches!(imp.bar_side.get(), Some(gtk::PositionType::Left | gtk::PositionType::Right));
        if beside {
            imp.picture_column.append(bar);
        } else {
            imp.content_column.append(bar);
        }
    }

    /// The path of the item shown.
    fn shown_path(&self) -> Option<Location> {
        let imp = self.imp();
        imp.paths.borrow().get(imp.index.get()).cloned()
    }

    /// Fills the status bar for the item shown. Its resolution and frame rate come from its metadata, which is read in
    /// the background the first time; the bar is filled again once it is.
    fn refresh_status(&self) {
        let imp = self.imp();
        let overlay_wants_it = imp.media_overlay.get().is_some_and(MediaOverlay::any_enabled);
        if !imp.status_shown.get() && !overlay_wants_it {
            return;
        }
        let Some(path) = self.shown_path() else { return };
        let (index, len) = (imp.index.get(), imp.paths.borrow().len());
        imp.status_counter.set_label(&format!("[{}/{}]", index + 1, len));
        imp.status_name.set_label(&path.file_name().map_or_else(String::new, |name| name.to_string_lossy().into_owned()));
        imp.status_tags.set_label("");
        imp.status_tags.set_visible(false);
        imp.status_performers.set_label("");
        imp.status_performers.set_visible(false);
        *imp.enrichment.borrow_mut() = None;
        *imp.status_title.borrow_mut() = None;
        // The file is read on a worker, so a slow or remote file does not hold up the viewer. What another
        // system knows of it is looked up there too, by what the file is: a local file Stash also has is found
        // by its hash, and its tags, performers, rating and watching there fill in what rsimgv does not hold.
        let stat_path = path.clone();
        let weak = self.downgrade();
        glib::spawn_future_local(async move {
            let stat = vfs::stat(&stat_path).await.map(|file| (file.size, file.modified.unwrap_or_default(), file.tags, file.performers, file.title));
            let enriched = vfs::enrich(&stat_path).await;
            let Some(viewer) = weak.upgrade() else { return };
            if viewer.shown_path().as_ref() != Some(&path) {
                return;
            }
            *viewer.imp().enrichment.borrow_mut() = enriched.clone();
            *viewer.imp().status_title.borrow_mut() = enriched
                .as_ref()
                .and_then(|enriched| enriched.title.clone())
                .map(|title| title.trim().to_owned())
                .filter(|title| !title.is_empty());
            // The file is only shown if it is still the one shown when its stat returns.
            if let Ok((size, mtime, tags, performers, title)) = stat {
                if let Some(title) = title.map(|title| title.trim().to_owned()).filter(|title| !title.is_empty()) {
                    *viewer.imp().status_title.borrow_mut() = Some(title);
                }
                let tags = if tags.is_empty() {
                    enriched.as_ref().map_or_else(Vec::new, |enriched| enriched.tags.clone())
                } else {
                    tags
                };
                let performers = if performers.is_empty() {
                    enriched.as_ref().map_or_else(Vec::new, |enriched| enriched.performers.clone())
                } else {
                    performers
                };
                viewer.show_file_status(&path, size, mtime, &tags, &performers);
            }
            viewer.refresh_watch_stats();
            viewer.refresh_overlay();
        });
    }

    /// Shows the size and metadata of the shown file at `path`, which has `size` bytes and was modified at `mtime`.
    fn show_file_status(&self, path: &Location, size: u64, mtime: i64, tags: &[String], performers: &[String]) {
        let imp = self.imp();
        if self.shown_path().as_ref() != Some(path) {
            return;
        }
        imp.status_size.set_label(&glib::format_size(size).to_string());
        let tags_text = if tags.is_empty() {
            String::new()
        } else {
            format!("Tags: {}", tags.join(", "))
        };
        imp.status_tags.set_label(&tags_text);
        imp.status_tags.set_visible(!tags.is_empty());
        let performers_text = if performers.is_empty() {
            String::new()
        } else {
            format!("Performers: {}", performers.join(", "))
        };
        imp.status_performers.set_label(&performers_text);
        imp.status_performers.set_visible(!performers.is_empty());
        let path = path.clone();

        let metadata = MediaInfo::shared().get(&path, mtime, size).or_else(|| {
            // The request is only wanted while this item is still the one shown.
            let (weak_wanted, wanted_path) = (self.downgrade(), path.clone());
            let weak_ready = self.downgrade();
            MediaInfo::shared().request(
                &path,
                mtime,
                size,
                move || weak_wanted.upgrade().is_some_and(|viewer| viewer.shown_path().as_ref() == Some(&wanted_path)),
                move || {
                    if let Some(viewer) = weak_ready.upgrade() {
                        viewer.refresh_status();
                    }
                },
            )
        });
        let resolution = metadata.as_ref().and_then(|metadata| Some(format!("{} × {}", metadata.width?, metadata.height?)));
        // Only a video has a frame rate worth showing; a picture's would be meaningless.
        let fps = metadata
            .as_ref()
            .filter(|_| is_video(&path))
            .and_then(|metadata| metadata.frame_rate)
            .map(crate::fs::metadata::format_fps);
        for (label, text) in [(&imp.status_resolution, resolution), (&imp.status_fps, fps)] {
            label.set_label(text.as_deref().unwrap_or_default());
            label.set_visible(text.is_some());
        }
    }

    /// Puts the largest thumbnail already made for the video at `path` behind it, blurred, if there is one. None is made.
    fn show_backdrop(&self, path: &Location) {
        let (weak, path) = (self.downgrade(), path.clone());
        glib::spawn_future_local(async move {
            let stamp = crate::fs::thumbnail::stamp(&path);
            let Some(texture) = Thumbnails::shared().best_existing(&path, stamp).await else { return };
            let Some(viewer) = weak.upgrade() else { return };
            // Only if the video is still the one shown, and does not already cover the view with its own frames.
            let covered = viewer.imp().media.borrow().as_ref().and_then(|media| media.downcast_ref::<crate::mpv::MpvStream>()).is_some_and(|stream| stream.has_frame());
            if viewer.shown_path().as_ref() == Some(&path) && viewer.imp().media.borrow().is_some() && !covered {
                viewer.imp().backdrop.set_texture(Some(&texture));
            }
        });
    }

    /// The scale of the surface the picture is on, which may be fractional, or the widget's whole-number scale before it has one.
    fn display_scale(&self) -> f64 {
        let picture = &self.imp().picture;
        picture.native().and_then(|native| native.surface()).map_or_else(|| f64::from(picture.scale_factor()), |surface| surface.scale())
    }

    /// Gives the video shown the display's scale.
    fn apply_display_scale(&self) {
        let stream = self.imp().media.borrow().as_ref().and_then(|media| media.downcast_ref::<crate::mpv::MpvStream>().cloned());
        if let Some(stream) = stream {
            stream.set_scale(self.display_scale());
        }
    }

    /// Follows the scale of the surface the picture is on, so a video is rendered at the right size after the window moves to
    /// a display with another scale.
    fn watch_display_scale(&self) {
        let imp = self.imp();
        let Some(surface) = imp.picture.native().and_then(|native| native.surface()) else { return };
        if imp.scale_watch.borrow().as_ref().is_some_and(|(watched, _)| *watched == surface) {
            return;
        }
        let weak = self.downgrade();
        let handler = surface.connect_scale_notify(move |_| {
            if let Some(viewer) = weak.upgrade() {
                viewer.apply_display_scale();
            }
        });
        if let Some((old, old_handler)) = imp.scale_watch.replace(Some((surface, handler))) {
            old.disconnect(old_handler);
        }
        self.apply_display_scale();
    }

    /// Shows the item at `index`, replacing the one before it.
    fn load(&self, index: usize) {
        let imp = self.imp();
        let Some(path) = imp.paths.borrow().get(index).cloned() else { return };
        let len = imp.paths.borrow().len();
        self.release();
        imp.load_from_start.set(imp.ignore_saved_position.take());
        imp.delay_video.set(imp.delay_next.take() && imp.shown_any.get() && imp.video_start_delay.get() > 0);
        imp.index.set(index);
        imp.thumbnail_bar.select(index);

        let name = path.file_name().map_or_else(String::new, |name| name.to_string_lossy().into_owned());
        imp.filename.set_label(&name);
        imp.position.set_label(&format!("{} / {}", index + 1, len));
        self.refresh_status();
        self.update_navigation(index, len);

        // The file's settings are read on a worker thread: the content hash reads the file, and the settings file is parsed.
        // With none kept, the file is not read. The viewing history is keyed by the same hash, so it is read too when
        // the history is on.
        let keep = imp.remember.get().enabled || imp.history.get().enabled;
        // A video is played from a path, so one without a path is copied to the cache first. The next load ends the copy.
        let cancel = gio::Cancellable::new();
        imp.copying.replace(Some(cancel.clone()));
        let weak = self.downgrade();
        glib::spawn_future_local(async move {
            let settings = gio::spawn_blocking({
                let path = path.clone();
                move || if keep { FileSettings::for_file(&path).ok() } else { None }
            })
            .await
            .ok()
            .flatten();
            let source = if is_video(&path) {
                vfs::local_copy(&path, &cancel).await.map(Some)
            } else {
                Ok(None)
            };
            let Some(viewer) = weak.upgrade() else { return };
            if cancel.is_cancelled() {
                return;
            }
            match source {
                Ok(source) => viewer.finish_load(index, path, source, settings),
                Err(err) => viewer.announce(&format!("Could not open {}: {err}", path.name()), true),
            }
        });
    }

    /// Shows the item at `index`, `path`, once its settings are read. Nothing is shown if another item was asked for
    /// in the meantime.
    fn finish_load(&self, index: usize, path: Location, source: Option<std::path::PathBuf>, settings: Option<FileSettings>) {
        let imp = self.imp();
        if imp.index.get() != index || imp.paths.borrow().get(index) != Some(&path) {
            return;
        }
        let video = is_video(&path);
        // A video stepped to from another item starts after a short wait, which the next step cancels.
        // The wait commits nothing yet: the watch session (and the favourite) belong to the item the
        // timer actually shows, so they are prepared below the delay, not before it.
        if video && imp.delay_video.replace(false) {
            let weak = self.downgrade();
            let source = glib::timeout_add_local_once(std::time::Duration::from_millis(imp.video_start_delay.get()), move || {
                let Some(viewer) = weak.upgrade() else { return };
                viewer.imp().video_start.take();
                viewer.finish_load(index, path, source, settings);
            });
            imp.video_start.replace(Some(source));
            return;
        }
        self.prepare_watch(settings.as_ref());
        self.refresh_favourite();
        imp.shown_any.set(true);
        if let Some(source) = source {
            // The output aspect ratio is kept for the video when the settings say to, and the video's own is used otherwise.
            let aspect = settings
                .as_ref()
                .filter(|_| imp.remember.get().aspect)
                .and_then(|settings| settings.get_str("aspect"))
                .filter(|aspect| crate::mpv::framing::aspect_from_name(aspect).is_some())
                .map(str::to_owned);
            imp.aspect.replace(aspect.clone());
            let output_aspect = aspect.as_deref().and_then(crate::mpv::framing::aspect_from_name);
            // libmpv plays the video if it is chosen and starts; otherwise GTK's media backend does.
            let media: gtk::MediaStream = imp
                .use_mpv
                .get()
                .then(|| match self.root().map(|root| root.upcast::<glib::Object>()) {
                    // The stream plays through its own window's slot, so windows play independently.
                    Some(owner) => crate::mpv::MpvStream::for_path_in(&owner, &source, &imp.mpv_options.borrow()),
                    None => crate::mpv::MpvStream::for_path(&source, &imp.mpv_options.borrow()),
                })
                .flatten()
                .map(|stream| {
                    // Each video plays at the speed it was left at, or normal speed.
                    let speed = settings.as_ref().filter(|_| imp.remember.get().speed).and_then(|settings| settings.get_f64("speed")).unwrap_or(1.0);
                    stream.set_speed(speed);
                    stream.set_framing(imp.framing.get());
                    stream.set_aspect(output_aspect);
                    self.load_timeline(settings.as_ref());
                    // The keyframe the video has reached applies as it plays or is skipped to.
                    stream.connect_notify_local(Some("timestamp"), {
                        let weak = self.downgrade();
                        move |_, _| {
                            if let Some(viewer) = weak.upgrade() {
                                viewer.follow_timeline();
                            }
                        }
                    });
                    if let Some(crop) = settings.as_ref().and_then(saved_crop) {
                        if let Some(crops) = VideoCrops::shared() {
                            let _ = crops.set(&path, crop);
                        }
                        stream.lock_crop(crop);
                    }
                    // Once its frames are up the stream fills the view itself, with the picture over its backdrop or black, so the
                    // thumbnail behind it is not drawn under every frame. GTK's own player leaves bars, which the thumbnail fills.
                    stream.connect_first_frame({
                        let weak = self.downgrade();
                        move |stream| {
                            let Some(viewer) = weak.upgrade() else { return };
                            let shown = viewer.imp().media.borrow().as_ref().is_some_and(|media| media == stream.upcast_ref::<gtk::MediaStream>());
                            if shown {
                                viewer.imp().backdrop.set_texture(None);
                            }
                        }
                    });
                    if let Some(orientation) = settings.as_ref().filter(|_| imp.remember.get().rotation).and_then(saved_orientation) {
                        stream.set_orientation(orientation);
                    }
                    self.start_svp(&stream);
                    // Frames are rendered at device pixels, so the video and its OSD are drawn at the display's scale.
                    stream.set_scale(self.display_scale());
                    stream.upcast()
                })
                .unwrap_or_else(|| gtk::MediaFile::for_filename(&source).upcast());
            // The end of a video either repeats it or, with auto-advance on, moves to the next item. The step
            // waits until the notification has returned, since it releases the video that sent it.
            media.connect_ended_notify({
                let weak = self.downgrade();
                move |media| {
                    let Some(viewer) = weak.upgrade() else { return };
                    if media.is_ended() {
                        // Reaching the end is a view, whatever part of it was watched, and the visit is saved now.
                        viewer.count_watch_view();
                        viewer.finish_watch_session();
                    }
                    if !media.is_ended() || viewer.imp().repeat.get() || !viewer.imp().auto_advance.get() {
                        return;
                    }
                    glib::idle_add_local_once(move || viewer.advance_slideshow());
                }
            });
            media.set_loop(imp.repeat.get());
            // Below the thumbnail generator's higher levels, nothing is made while a video plays.
            media.connect_playing_notify(|media| Thumbnails::shared().set_media_playing(media, media.is_playing()));
            media.connect_error_notify(|media| {
                if let Some(err) = media.error() {
                    eprintln!("rsimgv: {err}");
                }
            });
            if let Some(page) = imp.video_page.get() {
                imp.pages.set_visible_child(page);
            }
            self.show_backdrop(&path);
            // The stream draws the video fitted to the area itself, and renders only the picture, so mpv's OSD sits in the video's corner.
            let fit = if media.is::<crate::mpv::MpvStream>() { gtk::ContentFit::Fill } else { gtk::ContentFit::Contain };
            imp.picture.set_content_fit(fit);
            imp.picture.set_paintable(Some(&media));
            // A video with a volume of its own starts at it. Every other starts at the application volume, whether it
            // has no stored volume or volumes are not remembered, so one video's volume does not carry over to the next.
            let remember = imp.remember.get();
            let saved = (remember.enabled && remember.volume)
                .then(|| settings.as_ref().and_then(|settings| settings.get_f64("volume")))
                .flatten();
            match saved {
                Some(volume) => imp.controls.set_audio(volume, settings.as_ref().and_then(|settings| settings.get_bool("muted")).unwrap_or(false)),
                None => imp.controls.set_audio(imp.app_volume.get(), false),
            }
            imp.audio_own.set(saved.is_some());
            imp.audio_at_load.set(imp.controls.audio());
            imp.controls.set_media(Some(&media));
            // Playing is requested once the stream is ready, since a request made before then is dropped. It starts
            // where it was left.
            let position = if imp.load_from_start.get() {
                None
            } else {
                settings.as_ref().filter(|_| imp.remember.get().position).and_then(|settings| settings.get_f64("position"))
            };
            let weak = self.downgrade();
            // A stream prepared late (after stepping on) must not seek or play: only the stream still
            // shown for this item, at this index, may act.
            let expected_stream = media.clone();
            let expected_path = path.clone();
            media.connect_prepared_notify(move |media| {
                if !media.is_prepared() {
                    return;
                }
                let Some(viewer) = weak.upgrade() else { return };
                let imp = viewer.imp();
                let still_shown = imp.media.borrow().as_ref().is_some_and(|shown| shown == &expected_stream)
                    && imp.index.get() == index
                    && imp.paths.borrow().get(index) == Some(&expected_path);
                if !still_shown {
                    return;
                }
                if let Some(position) = position {
                    let duration = media.duration() as f64 / 1_000_000.0;
                    if media.is_seekable() && (duration <= 0.0 || position < duration - POSITION_MARGIN) {
                        media.seek((position * 1_000_000.0) as i64);
                    }
                }
                // A video prepared while the viewer is hidden waits for it to come back rather than playing unseen.
                if imp.suspended.get() {
                    imp.resume_playing.set(true);
                } else {
                    media.play();
                }
            });
            imp.media.replace(Some(media));
            self.begin_watch_session();
            self.refresh_overlay();
        } else {
            imp.pages.set_visible_child(&*imp.canvas);
            let remember = imp.remember.get();
            let placement = settings
                .as_ref()
                .filter(|_| remember.zoom)
                .and_then(Placement::from_settings)
                .map(|placement| if remember.pan { placement } else { placement.centered() });
            let orientation = settings.as_ref().filter(|_| remember.rotation).and_then(saved_orientation);
            self.show_picture(index, &path, placement, orientation);
            self.prefetch_neighbours(index);
        }
        imp.file_settings.replace(settings);
        imp.controls_revealer.set_visible(video);
        self.sync_overlay_tick();
        self.update_edit_controls();
        self.update_zoom_indicator();
        self.emit_by_name::<()>("item-changed", &[&path.to_stored()]);
    }

    /// Shows the picture at `path`, the item at `index`, once it is decoded. A picture decoded ahead is shown at once. A
    /// decode that finishes after another item is shown is not shown.
    fn show_picture(&self, _index: usize, path: &Location, placement: Option<Placement>, orientation: Option<Orientation>) {
        let imp = self.imp();
        let ahead = {
            let mut prefetched = imp.prefetched.borrow_mut();
            prefetched.iter().position(|(ahead, _, _)| ahead == path).map(|position| prefetched.remove(position))
        };
        if let Some((_, pixels, upscaled)) = ahead {
            self.set_picture(&pixels, upscaled, placement, orientation);
            return;
        }
        let prefer_upscaled = !imp.prefer_original.get();
        let weak = self.downgrade();
        let path = path.clone();
        glib::spawn_future_local(async move {
            let decoded = decode_picture(path.clone(), prefer_upscaled).await;
            let Some(viewer) = weak.upgrade() else { return };
            if viewer.shown_path().as_ref() != Some(&path) || viewer.imp().media.borrow().is_some() {
                return;
            }
            match decoded {
                Some((pixels, upscaled)) => viewer.set_picture(&pixels, upscaled, placement, orientation),
                // A picture that cannot be read is waited on all the same, so a slideshow moves on from it rather than stopping.
                None => viewer.arm_slideshow(),
            }
        });
    }

    /// Puts the decoded picture on the canvas, at the placement it was left at.
    fn set_picture(&self, pixels: &Pixels, upscaled: bool, placement: Option<Placement>, orientation: Option<Orientation>) {
        let imp = self.imp();
        imp.upscaled_shown.set(upscaled);
        imp.canvas.set_texture(Some(pixels.texture()));
        // The zoom settles as the picture is first laid out, which is no change of the user's.
        imp.zoom_settles.set(Some(std::time::Instant::now() + std::time::Duration::from_millis(500)));
        // Turned first, as the placement is of the picture as it was shown turned.
        if let Some(orientation) = orientation {
            imp.canvas.set_orientation(orientation);
        }
        if let Some(placement) = placement {
            imp.canvas.restore(placement);
        }
        if imp.comparing.get() && upscaled {
            self.show_comparison();
        }
        self.update_edit_controls();
        self.update_zoom_indicator();
        self.begin_watch_session();
        self.arm_slideshow();
    }

    /// Decodes the original of the upscaled picture shown, and puts it on the canvas beside the copy.
    fn show_comparison(&self) {
        let imp = self.imp();
        let index = imp.index.get();
        let Some(path) = imp.paths.borrow().get(index).cloned() else { return };
        let weak = self.downgrade();
        glib::spawn_future_local(async move {
            let Some((pixels, _)) = decode_picture(path.clone(), false).await else { return };
            let Some(viewer) = weak.upgrade() else { return };
            let imp = viewer.imp();
            // Not shown if the picture has changed, or the comparison was turned off, while it was decoded.
            if viewer.shown_path().as_ref() == Some(&path) && imp.comparing.get() && imp.upscaled_shown.get() && imp.media.borrow().is_none() {
                imp.canvas.set_compare(Some(pixels.texture()));
            }
        });
    }

    /// Decodes the pictures either side of the item at `index`, so that stepping to them shows them at once.
    fn prefetch_neighbours(&self, index: usize) {
        let imp = self.imp();
        if !imp.preloading.get() {
            return;
        }
        let paths = imp.paths.borrow();
        let len = paths.len();
        let end = imp.folder_end.get();
        let ahead: Vec<Location> = [step_index(index, len, false, end), step_index(index, len, true, end)]
            .into_iter()
            .flatten()
            .filter_map(|neighbour_index| paths.get(neighbour_index).cloned())
            .filter(|path| !is_video(path))
            .collect();
        drop(paths);
        let prefer_upscaled = !imp.prefer_original.get();
        for path in ahead {
            let weak = self.downgrade();
            glib::spawn_future_local(async move {
                let Some((pixels, upscaled)) = decode_picture(path.clone(), prefer_upscaled).await else { return };
                let Some(viewer) = weak.upgrade() else { return };
                // Turned off while this was being decoded.
                if !viewer.imp().preloading.get() {
                    return;
                }
                let mut prefetched = viewer.imp().prefetched.borrow_mut();
                if prefetched.len() >= PREFETCHED {
                    prefetched.remove(0);
                }
                prefetched.push((path, pixels, upscaled));
            });
        }
    }

    /// Clears the shown item: a video is paused and released, and the picture is emptied.
    fn release(&self) {
        // Leaving the item ends any edit on it (discarded, its original picture put back so its view settings
        // are saved as they were) before the item is cleared.
        if self.imp().edit_mode.get() {
            self.cancel_image_edit_inner(false);
        }
        // Leaving the item ends any crop edit on it (cancelled, framing restored) before its stream
        // is stopped below, so an edit can never outlive the video it was started on.
        self.finish_crop_edit(None);
        let imp = self.imp();
        if let Some(source) = imp.video_start.take() {
            source.remove();
        }
        if let Some(cancel) = imp.copying.take() {
            cancel.cancel();
        }
        self.cancel_slideshow();
        self.finish_watch_session();
        imp.watch_hash.take();
        imp.watch_rating.set(None);
        imp.enrichment.borrow_mut().take();
        imp.status_title.borrow_mut().take();
        imp.watch_stored.set((0, 0.0));
        imp.watch_session.set(WatchSession::default());
        imp.watch_last_tick.set(None);
        imp.watch_shown.set((u64::MAX, u64::MAX, false, u8::MAX));
        imp.status_views.set_visible(false);
        self.hide_overlay();
        self.cancel_svp_timer();
        imp.svp_held.set(false);
        imp.svp_filter.take();
        imp.svp_announcement.take();
        let settings = imp.file_settings.take();
        let media = imp.media.take();
        let mut changes = match &media {
            Some(media) => {
                let mut changes = video_settings(media);
                if let Some(stream) = media.downcast_ref::<crate::mpv::MpvStream>() {
                    changes.extend(orientation_settings(stream.orientation()));
                }
                // The volume is kept only if the video has one of its own and it changed while the video was up; a
                // level it merely took from the application volume is not the video's to keep.
                let audio = imp.controls.audio();
                if imp.audio_own.get() && audio != imp.audio_at_load.get() {
                    changes.push(("volume", Some(audio.0.into())));
                    changes.push(("muted", audio.1.then(|| true.into())));
                }
                // The output aspect ratio is kept as the ratio's name, or cleared when the video's own is used.
                changes.push(("aspect", imp.aspect.borrow().clone().map(serde_yaml_ng::Value::String)));
                changes
            }
            None if imp.canvas.texture().is_some() => {
                let mut changes = Placement::to_settings(imp.canvas.placement());
                changes.extend(orientation_settings(imp.canvas.orientation()));
                changes
            }
            None => Vec::new(),
        };
        // What is not kept is neither written nor cleared, so it is as it was when it is kept again.
        let remember = imp.remember.get();
        changes.retain(|(key, _)| remember.keeps(key));
        if let Some(mut settings) = settings {
            // Saved on a worker thread, so the write does not hold up the window.
            std::thread::spawn(move || {
                if let Err(err) = settings.apply(changes) {
                    eprintln!("rsimgv: could not save the file's settings: {err}");
                }
            });
        }
        // Only this window's stream is unregistered; another window's playing stream keeps thumbnails paused.
        if let Some(media) = &media {
            Thumbnails::shared().set_media_playing(media, false);
        }
        if let Some(media) = media {
            media.set_playing(false);
            // The video is stopped now, rather than when the stream is finally freed.
            if let Some(stream) = media.downcast_ref::<crate::mpv::MpvStream>() {
                stream.stop();
            }
        }
        imp.controls.set_media(None);
        imp.audio_own.set(false);
        imp.picture.set_paintable(None::<&gdk::Paintable>);
        imp.backdrop.set_texture(None);
        imp.canvas.set_texture(None);
        self.update_edit_controls();
    }

    /// Plays the video shown again from where it was left, so it is made with the current mpv config. Does nothing
    /// when no video is shown.
    pub fn reload_video(&self) {
        let imp = self.imp();
        if imp.media.borrow().is_some() {
            self.load(imp.index.get());
        }
    }

    /// Moves to the item before or after the one shown. Past the first or last item, what happens is up to `folder_end`.
    pub fn step(&self, forward: bool) {
        let imp = self.imp();
        let len = imp.paths.borrow().len();
        let end = imp.folder_end.get();
        match step_index(imp.index.get(), len, forward, end) {
            Some(index) => {
                self.delay_next_video();
                self.load(index);
            }
            None if end == FolderEnd::NextFolder => self.emit_by_name::<()>("folder-end-reached", &[&forward]),
            None => {}
        }
    }

    /// In fullscreen, shows the header when the pointer reaches the top edge, keeps it while the pointer is over
    /// it or within a buffer below it, and hides it a while after the pointer moves away, unless it is pinned.
    fn reveal_header(&self, pointer: Option<(f64, f64)>) {
        let imp = self.imp();
        let header = &*imp.header;
        if !imp.fullscreen.get() || imp.pinned.get() || imp.edit_mode.get() {
            header.set_reveal_child(true);
            return;
        }
        let shown = header.reveals_child();
        let depth = if shown { f64::from(imp.header_bar.height()) + BAR_BUFFER } else { BAR_EDGE_ZONE };
        let near = imp.pinned.get() || pointer.is_some_and(|(_, y)| y < depth);
        if near {
            if let Some(source) = imp.header_hide.take() {
                source.remove();
            }
            header.set_reveal_child(true);
        } else if shown && imp.header_hide.borrow().is_none() {
            let weak = self.downgrade();
            let source = glib::timeout_add_local_once(std::time::Duration::from_millis(BAR_HIDE_MS), move || {
                let Some(viewer) = weak.upgrade() else { return };
                viewer.imp().header_hide.take();
                if !viewer.imp().pinned.get() {
                    viewer.imp().header.set_reveal_child(false);
                }
            });
            imp.header_hide.replace(Some(source));
        }
    }

    /// Shows the title bar when the pointer is near the top edge and the controls near the bottom, and an
    /// thumbnail bar when the pointer is over its edge. `None` (the pointer left the viewer) hides
    /// them all, except the volume slider keeps the controls open.
    fn reveal_near(&self, pointer: Option<(f64, f64)>) {
        let imp = self.imp();
        imp.pointer.set(pointer);
        // While a crop is being edited, the pointer drags its edges and types into its boxes rather than bringing up the
        // header, the bars or the controls.
        if imp.crop_editor.borrow().is_some() {
            return;
        }
        let (width, height) = (f64::from(self.width()), f64::from(self.height()));
        let layout = imp.controls_layout.get();
        let bottom = match pointer {
            _ if imp.pinned.get() => true,
            // Near the controls wherever they are, and as before anywhere along the bottom while they are down there.
            Some((x, y)) => self.near_controls(x, y) || (layout.y > 0.66 && y > height * (1.0 - REVEAL_FRACTION)),
            None => false,
        };
        self.reveal_header(pointer);
        // Unlocked, the controls stay up to be dragged.
        imp.controls_revealer.set_reveal_child(bottom || imp.controls.is_volume_open() || imp.controls.is_chapters_open() || imp.controls_peek.borrow().is_some() || !layout.locked);

        if !imp.bar_overlay.get() {
            // Beside the picture, the bar is always shown.
        } else if !imp.bar_shown.get() {
            if let Some(source) = imp.bar_hide.take() {
                source.remove();
            }
            imp.bar_revealer.set_reveal_child(false);
        } else if imp.bar_peek.borrow().is_none() {
            // Hidden, the bar shows when the pointer comes near the edge; shown, it stays while the pointer
            // is over it or within a buffer of it, and hides a while after the pointer moves away.
            let side = imp.bar_side.get().unwrap_or(gtk::PositionType::Bottom);
            let shown = imp.bar_revealer.reveals_child();
            let depth = if shown {
                let (_, natural, _, _) = imp.thumbnail_bar.measure(
                    if matches!(side, gtk::PositionType::Top | gtk::PositionType::Bottom) {
                        gtk::Orientation::Vertical
                    } else {
                        gtk::Orientation::Horizontal
                    },
                    -1,
                );
                f64::from(natural) + BAR_BUFFER
            } else {
                BAR_EDGE_ZONE
            };
            let near = imp.thumbnail_bar.is_dragging()
                || imp.pinned.get()
                || imp.bar_pinned.get()
                || pointer.is_some_and(|(x, y)| match side {
                    gtk::PositionType::Top => y < depth,
                    gtk::PositionType::Bottom => y > height - depth,
                    gtk::PositionType::Left => x < depth,
                    _ => x > width - depth,
                });
            if near {
                if let Some(source) = imp.bar_hide.take() {
                    source.remove();
                }
                imp.bar_revealer.set_reveal_child(true);
            } else if shown && imp.bar_hide.borrow().is_none() {
                let weak = self.downgrade();
                let source = glib::timeout_add_local_once(std::time::Duration::from_millis(BAR_HIDE_MS), move || {
                    let Some(viewer) = weak.upgrade() else { return };
                    viewer.imp().bar_hide.take();
                    viewer.imp().bar_revealer.set_reveal_child(false);
                });
                imp.bar_hide.replace(Some(source));
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::path::PathBuf;

    /// The pictures either side of the one shown are decoded ahead only while preloading is on.
    pub(crate) fn run_scenarios() {
        let root = std::env::temp_dir().join(format!("rsimgv-viewer-preload-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let paths: Vec<PathBuf> = ["a.png", "b.png", "c.png"].iter().map(|name| root.join(name)).collect();
        for path in &paths {
            let pixbuf = gtk::gdk_pixbuf::Pixbuf::new(gtk::gdk_pixbuf::Colorspace::Rgb, false, 8, 8, 8).unwrap();
            pixbuf.savev(path, "png", &[]).unwrap();
        }
        let pump = |until: &dyn Fn() -> bool| {
            let context = glib::MainContext::default();
            let deadline = std::time::Instant::now() + std::time::Duration::from_millis(1000);
            while !until() && std::time::Instant::now() < deadline {
                if !context.iteration(false) {
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
            }
        };

        let viewer: MediaViewer = glib::Object::new();
        let imp = viewer.imp();
        imp.paths.replace(paths.iter().map(crate::vfs::Location::local).collect());
        viewer.set_preloading(true);
        viewer.prefetch_neighbours(1);
        pump(&|| imp.prefetched.borrow().len() == 2);
        assert_eq!(imp.prefetched.borrow().len(), 2, "both neighbours are decoded");

        viewer.set_preloading(false);
        assert!(imp.prefetched.borrow().is_empty(), "turning it off lets them go");
        viewer.prefetch_neighbours(1);
        pump(&|| false);
        assert!(imp.prefetched.borrow().is_empty(), "nothing is decoded while it is off");

        // A decode under way when it is turned off is not kept.
        viewer.set_preloading(true);
        viewer.prefetch_neighbours(1);
        viewer.set_preloading(false);
        pump(&|| false);
        assert!(imp.prefetched.borrow().is_empty(), "a decode under way is not kept");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn steps_past_the_end_follow_the_setting() {
        assert_eq!(step_index(2, 3, true, FolderEnd::Stop), None);
        assert_eq!(step_index(2, 3, true, FolderEnd::NextFolder), None, "the window moves to the next folder");
        assert_eq!(step_index(2, 3, true, FolderEnd::Loop), Some(0));
        assert_eq!(step_index(0, 3, false, FolderEnd::Loop), Some(2));
        assert_eq!(step_index(1, 3, true, FolderEnd::Loop), Some(2), "looping changes only the ends");
        assert_eq!(step_index(0, 1, true, FolderEnd::Loop), None, "a lone item has nothing to loop to");
        assert_eq!(step_index(0, 0, true, FolderEnd::Loop), None);
        assert_eq!(FolderEnd::from_name("next-folder"), FolderEnd::NextFolder);
        assert_eq!(FolderEnd::from_name("unknown"), FolderEnd::Stop);
    }

    #[test]
    fn neighbours_stop_at_either_end() {
        assert_eq!(neighbour(0, 3, false), None);
        assert_eq!(neighbour(1, 3, false), Some(0));
        assert_eq!(neighbour(1, 3, true), Some(2));
        assert_eq!(neighbour(2, 3, true), None);
        assert_eq!(neighbour(0, 0, true), None);
    }

    #[test]
    fn the_nearest_side_is_measured_as_a_share() {
        assert_eq!(nearest_side(10.0, 300.0, 1000, 600), gtk::PositionType::Left);
        assert_eq!(nearest_side(990.0, 300.0, 1000, 600), gtk::PositionType::Right);
        assert_eq!(nearest_side(500.0, 5.0, 1000, 600), gtk::PositionType::Top);
        assert_eq!(nearest_side(500.0, 590.0, 1000, 600), gtk::PositionType::Bottom);
        // 100px from the left of 1000 is nearer, as a share, than 100px from the bottom of 600.
        assert_eq!(nearest_side(100.0, 500.0, 1000, 600), gtk::PositionType::Left);
    }

    #[test]
    fn a_shuffled_pass_shows_every_other_item_once() {
        // Whatever the random numbers are, every item but the one skipped comes up once.
        for seed in 0..20usize {
            let mut state = seed;
            let order = shuffled_others(6, 2, |bound| {
                state = state.wrapping_mul(31).wrapping_add(7);
                state % bound
            });
            let mut sorted = order.clone();
            sorted.sort_unstable();
            assert_eq!(sorted, [0, 1, 3, 4, 5]);
        }
        assert!(shuffled_others(1, 0, |_| 0).is_empty());
    }
}
