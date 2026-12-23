//! A small, safe wrapper over libmpv: a player that loads files, takes commands and properties, reports
//! events, and renders frames in software into memory, on a thread of its own (see `render`), for GTK to show. Each player
//! listens for mpv JSON IPC on `/tmp/rsimgv-mpv-<pid in hex>`. See `stream` for the GTK side.

pub mod framing;
pub mod svp;
mod gl;
mod render;
mod stream;
mod sys;

pub use framing::{CropRect, Framing};
pub use render::RenderedFrame;
pub use stream::{release_window_slots, set_render_with_opengl, MpvStream};

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::ffi::{CStr, CString};
use std::io::{BufRead, BufReader, Write};
use std::os::raw::{c_char, c_int, c_void};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use gtk::gio;
use gtk::gio::prelude::*;

use crate::media::chapters::Chapter;
use crate::media::orientation::Orientation;
use crate::media::zoom::Zoom;
use render::{RenderGate, RenderThread};

/// An event from the player, as `Player::next_event` reports it.
#[derive(Debug)]
pub enum Event {
    FileLoaded,
    /// The file ended: at its end, or by an error with its message.
    EndFile { error: Option<String> },
    PlaybackRestart,
    VideoReconfig,
    /// An observed property changed, with the id it was observed under; `None` when it has no value.
    Double(u64, Option<f64>),
    Flag(u64, Option<bool>),
    /// What the cropdetect filter had found when `Player::request_detected_crop` asked, if it had found anything.
    Crop(Option<CropRect>),
    /// The frame an async `screenshot-raw` command captured, or why it could not.
    Screenshot(Result<Frame, String>),
    Shutdown,
    Other,
}

/// The id the reply to `Player::request_detected_crop` comes back under, apart from the ids of observed properties.
const REPLY_CROP: u64 = 1 << 32;

/// The id the output's rotation is observed under, and the one the reply that confirms it comes back under. The player
/// handles both itself, as a frame may not be rendered until the rotation is known to be none.
const OBSERVE_ROTATION: u64 = 1 << 33;
const REPLY_ROTATION: u64 = 1 << 34;
/// The id an async screenshot-raw command's reply comes back under.
const REPLY_SCREENSHOT: u64 = 1 << 35;

/// How many times the player tries to turn rotation back off, after a check finds the output rotated, before it gives up on
/// rendering until the video is reconfigured.
const ROTATION_RETRIES: u32 = 2;

/// A callback libmpv calls from its own threads.
type Wakeup = Box<dyn Fn() + Send + Sync>;

unsafe extern "C" fn call_wakeup(data: *mut c_void) {
    // SAFETY: `data` is the `Wakeup` boxed in `set_wakeup`, which outlives the player.
    let callback = unsafe { &*(data as *const Wakeup) };
    // A panic must not unwind across this FFI boundary (that aborts the process); contain it and report it.
    if let Err(payload) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| callback())) {
        eprintln!("rsimgv: mpv: wakeup callback panicked: {}", panic_text(&payload));
    }
}

/// The message of a caught panic, for logging at the FFI boundaries that contain panics.
fn panic_text(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(text) = payload.downcast_ref::<&str>() {
        (*text).to_owned()
    } else if let Some(text) = payload.downcast_ref::<String>() {
        text.clone()
    } else {
        "unknown panic".to_owned()
    }
}

/// The text of a libmpv error code.
fn error_text(code: c_int) -> String {
    // SAFETY: libmpv returns a static string for every code.
    unsafe { CStr::from_ptr(sys::mpv_error_string(code)) }.to_string_lossy().into_owned()
}

fn check(code: c_int) -> Result<(), String> {
    if code < 0 { Err(error_text(code)) } else { Ok(()) }
}

/// One mpv.conf watcher subscription: an id, whether the watched-for object is still alive, and what to call when
/// the config changes. No strong reference to the watched-for object is kept, so a watcher whose object is gone is
/// pruned at the next change (and on the next registration); `unwatch_config` also ends a watch at once. This is
/// the same shape as the thumbnail generator's aggression watchers.
type ConfigSubscriber = (u64, Rc<dyn Fn() -> bool>, Rc<dyn Fn()>);

thread_local! {
    /// Bumped when mpv.conf changes, so the next player is made with the new file.
    static CONFIG_GENERATION: Cell<u64> = const { Cell::new(0) };
    /// Watches the config directory, made once by the first subscription and kept for as long as the app runs.
    static CONFIG_MONITOR: RefCell<Option<gio::FileMonitor>> = const { RefCell::new(None) };
    /// The options mpv.conf had when it was last read, to find what changed.
    static LAST_CONFIG: RefCell<BTreeMap<String, String>> = const { RefCell::new(BTreeMap::new()) };
    /// Every live window's mpv.conf subscription, fanned out to on a change.
    static CONFIG_SUBSCRIBERS: RefCell<Vec<ConfigSubscriber>> = const { RefCell::new(Vec::new()) };
    /// The next config subscription id to hand out.
    static CONFIG_SUBSCRIBE_NEXT: Cell<u64> = const { Cell::new(1) };
}

/// mpv's config and scripts live in `rsimgv/mpv` under the user's config directory, kept with rsimgv's settings.
pub fn config_dir() -> std::path::PathBuf {
    gtk::glib::user_config_dir().join("rsimgv").join("mpv")
}

/// How many times mpv.conf has changed since the app started.
pub fn config_generation() -> u64 {
    CONFIG_GENERATION.with(Cell::get)
}

/// Subscribes `on_change` to mpv.conf changes, for as long as `guard`'s object is alive, and returns the
/// subscription id. Every window subscribes for its own viewer, and a change is fanned out to all of them.
/// Subscribers whose object is gone are pruned at the next change and the next registration, but the owner can
/// also end the watch at once with `unwatch_config` (a window does so on destroy). Subscribing starts the one
/// directory monitor, shared by all subscribers.
pub fn watch_config<T: gtk::glib::object::ObjectType>(guard: gtk::glib::WeakRef<T>, on_change: impl Fn() + 'static) -> u64 {
    let id = CONFIG_SUBSCRIBE_NEXT.with(|next| next.replace(next.get() + 1));
    CONFIG_SUBSCRIBERS.with(|subscribers| {
        let mut subscribers = subscribers.borrow_mut();
        let _ = prune_config_subscribers(&mut subscribers);
        subscribers.push((id, Rc::new(move || guard.upgrade().is_some()), Rc::new(on_change)));
    });
    ensure_config_monitor();
    id
}

/// Ends the mpv.conf subscription `id`: it is not called again, and its entry leaves the list at once.
pub fn unwatch_config(id: u64) {
    CONFIG_SUBSCRIBERS.with(|subscribers| subscribers.borrow_mut().retain(|(subscriber, _, _)| *subscriber != id));
}

/// Drops the subscribers whose watched-for object is gone from `subscribers`, returning the live callbacks to call.
/// Whether each is alive is asked through the stored closures, which only upgrade a weak reference.
fn prune_config_subscribers(subscribers: &mut Vec<ConfigSubscriber>) -> Vec<Rc<dyn Fn()>> {
    let mut live = Vec::new();
    let mut dead = Vec::new();
    for (id, alive, callback) in subscribers.iter() {
        if alive() {
            live.push(callback.clone());
        } else {
            dead.push(*id);
        }
    }
    if !dead.is_empty() {
        subscribers.retain(|(id, _, _)| !dead.contains(id));
    }
    live
}

/// The live subscribers' callbacks, with the dead ones pruned from the list. The callbacks are returned rather
/// than called under a borrow, so a callback that subscribes or unsubscribes cannot panic on the borrow.
fn live_config_subscribers() -> Vec<Rc<dyn Fn()>> {
    CONFIG_SUBSCRIBERS.with(|subscribers| prune_config_subscribers(&mut subscribers.borrow_mut()))
}

/// Announces a changed mpv.conf to every live subscriber. With a single live subscriber — one window, as the app
/// has always run — a change that mpv accepts over IPC is applied to its player at once and nothing reloads, as
/// before. With several windows the IPC socket reaches only the player that bound it last, so the generation is
/// bumped instead and every live viewer's video is played again with the new file, as a removed option always was.
fn notify_config_subscribers(changed: &[(String, String)], removed: bool) {
    let subscribers = live_config_subscribers();
    // Options that were removed have no value to set back, so only a new player can drop them.
    if !removed && subscribers.len() <= 1 && set_properties(changed).is_ok() {
        return;
    }
    CONFIG_GENERATION.with(|generation| generation.set(generation.get() + 1));
    for subscriber in &subscribers {
        subscriber();
    }
}

/// Starts watching the config directory, once, the first time a subscriber arrives.
fn ensure_config_monitor() {
    if CONFIG_MONITOR.with(|monitor| monitor.borrow().is_some()) {
        return;
    }
    let dir = config_dir();
    if let Err(err) = std::fs::create_dir_all(&dir) {
        eprintln!("rsimgv: mpv: could not create {}: {err}", dir.display());
        return;
    }
    let monitor = match gio::File::for_path(&dir).monitor_directory(gio::FileMonitorFlags::NONE, gio::Cancellable::NONE) {
        Ok(monitor) => monitor,
        Err(err) => {
            eprintln!("rsimgv: mpv: could not watch {}: {err}", dir.display());
            return;
        }
    };
    LAST_CONFIG.with(|last| last.replace(read_config()));
    monitor.connect_changed(|_, file, _, event| {
        // A save can arrive as several events; the hint that writing is done comes once, after the last of them.
        let done = matches!(
            event,
            gio::FileMonitorEvent::ChangesDoneHint | gio::FileMonitorEvent::MovedIn | gio::FileMonitorEvent::Deleted
        );
        if !done || file.basename().as_deref() != Some(Path::new("mpv.conf")) {
            return;
        }
        let new = read_config();
        let (changed, removed) = LAST_CONFIG.with(|last| {
            let last = last.borrow();
            let changed: Vec<(String, String)> =
                new.iter().filter(|(name, value)| last.get(*name) != Some(value)).map(|(n, v)| (n.clone(), v.clone())).collect();
            let removed = last.keys().any(|name| !new.contains_key(name));
            (changed, removed)
        });
        LAST_CONFIG.with(|last| last.replace(new));
        if changed.is_empty() && !removed {
            return;
        }
        notify_config_subscribers(&changed, removed);
    });
    CONFIG_MONITOR.with(|slot| slot.replace(Some(monitor)));
}

/// Reads mpv.conf in the config directory, or nothing if there is none.
fn read_config() -> BTreeMap<String, String> {
    std::fs::read_to_string(config_dir().join("mpv.conf")).map(|text| parse_config(&text)).unwrap_or_default()
}

/// The options in an mpv config file, by name, with their values. Blank lines, comments, profile headers and
/// `include` lines are skipped; a bare `name` is `yes`, and `no-name` is `name=no`.
pub fn parse_config(text: &str) -> BTreeMap<String, String> {
    let mut options = BTreeMap::new();
    for line in text.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') || line.starts_with('[') || line.starts_with("include") {
            continue;
        }
        let (name, value) = match line.split_once('=') {
            Some((name, value)) => (name.trim(), value.trim()),
            None => match line.strip_prefix("no-") {
                Some(name) => (name, "no"),
                None => (line, "yes"),
            },
        };
        let value = value.strip_prefix('"').and_then(|value| value.strip_suffix('"')).unwrap_or(value);
        options.insert(name.to_owned(), value.to_owned());
    }
    options
}

/// The most bytes of one reply line from the player `set_properties` will read. mpv's replies here are a
/// few dozen bytes of JSON; this bound only stops a wedged or replaced socket at that path from filling
/// memory with a line that never ends, over the two seconds each read already waits.
const MAX_REPLY_BYTES: u64 = 1024 * 1024;

/// One line (without its end required) of at most `MAX_REPLY_BYTES` from the player's socket: the line, or
/// an error where the socket closed or the line runs past the bound with no end in sight.
fn read_reply_line<R: BufRead>(replies: &mut R) -> Result<String, String> {
    use std::io::Read as _;

    let mut line = String::new();
    let read = replies.by_ref().take(MAX_REPLY_BYTES).read_line(&mut line).map_err(|err| err.to_string())?;
    if read == 0 {
        return Err("mpv closed the socket".to_owned());
    }
    if line.len() as u64 >= MAX_REPLY_BYTES && !line.ends_with('\n') {
        return Err("mpv's reply is too large".to_owned());
    }
    Ok(line)
}

/// Sets each option on the running player through its JSON IPC socket, with mpv's `set_property` command. Fails
/// if there is no player to set them on, or if mpv does not accept one of them.
pub fn set_properties(changes: &[(String, String)]) -> Result<(), String> {
    let mut socket = UnixStream::connect(ipc_socket_path()).map_err(|err| err.to_string())?;
    socket.set_read_timeout(Some(Duration::from_secs(2))).map_err(|err| err.to_string())?;
    let mut replies = BufReader::new(socket.try_clone().map_err(|err| err.to_string())?);
    for (name, value) in changes {
        let request = serde_json::json!({"command": ["set_property", name, value]});
        writeln!(socket, "{request}").map_err(|err| err.to_string())?;
        // Replies come one per line; anything else on the socket is skipped.
        loop {
            let line = read_reply_line(&mut replies)?;
            let Ok(reply) = serde_json::from_str::<serde_json::Value>(&line) else { continue };
            let Some(error) = reply.get("error").and_then(serde_json::Value::as_str) else { continue };
            if error != "success" {
                return Err(format!("could not set {name}: {error}"));
            }
            break;
        }
    }
    Ok(())
}

/// The start of each player's mpv IPC socket name, which is followed by the process id in lowercase hex.
const SOCKET_PREFIX: &str = "rsimgv-mpv-";

/// Where the player's mpv IPC socket is: `/tmp/rsimgv-mpv-<pid>`, with the process id in lowercase hex.
pub fn ipc_socket_path() -> std::path::PathBuf {
    std::path::PathBuf::from(format!("/tmp/{SOCKET_PREFIX}{:x}", std::process::id()))
}

/// The `(device, inode)` of the file at `path`, or `None` when there is no file there to stat. Two players of one
/// process bind the same per-process socket path, each bind replacing the path's file, so the inode is what tells
/// a player's own socket from a later player's.
fn socket_identity(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(path).ok().map(|metadata| (metadata.dev(), metadata.ino()))
}

/// Whether a player that bound the socket with identity `bound` may unlink the path now showing `current`: only
/// when it is still its own socket. So with player A bound, then player B bound at the same path (a new file),
/// dropping A leaves B's socket in place and connectable, where an unconditional unlink would take it away.
fn should_unlink_socket(bound: Option<(u64, u64)>, current: Option<(u64, u64)>) -> bool {
    matches!((bound, current), (Some(bound), Some(current)) if bound == current)
}

/// Sets the C locale's number format process-wide.
///
/// libmpv refuses to start unless numbers are formatted the C way, and GTK sets the locale from the
/// environment at startup (`gtk_init` calls `setlocale(LC_ALL, "")`, which undoes a call made earlier).
/// Only the number format changes; text and dates stay localised. This is process-global state, so it must
/// not be done per-player (concurrently with parse/format work on other threads): `main` calls it before
/// the application runs and again from the app's startup handler, after GTK init and before any worker
/// thread or window exists. Calling it more than once at startup is harmless.
pub fn use_c_numeric_locale() {
    // SAFETY: a plain libc call with static strings; called once at startup on the main thread.
    unsafe {
        sys::setlocale(sys::LC_NUMERIC, c"C".as_ptr());
    }
}

/// Removes the IPC sockets left by players that are no longer running, such as after a crash. Sockets of running
/// processes, including other rsimgv windows, are kept.
pub fn remove_stale_sockets() {
    let Ok(entries) = std::fs::read_dir("/tmp") else { return };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let pid = name.to_str().and_then(|name| name.strip_prefix(SOCKET_PREFIX)).and_then(|hex| u32::from_str_radix(hex, 16).ok());
        let stale = pid.is_some_and(|pid| !std::path::Path::new(&format!("/proc/{pid}")).exists());
        if stale {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Options that would take the video out of rsimgv's window, so they are never applied from the user's options.
const EMBEDDING_OPTIONS: &[&str] = &["vo", "wid", "gpu-context", "fs", "fullscreen"];

/// mpv command line options as option names and values. Each option starts with `--` after a space or at the
/// start, and runs to the next one, so a value may hold spaces. `--no-name` is `name=no`, and a bare `--name`
/// is `name=yes`.
pub fn parse_options(text: &str) -> Vec<(String, String)> {
    let mut starts: Vec<usize> = text
        .match_indices("--")
        .map(|(index, _)| index)
        .filter(|&index| index == 0 || text[..index].ends_with(char::is_whitespace))
        .collect();
    starts.dedup();
    let mut options = Vec::new();
    for (position, &start) in starts.iter().enumerate() {
        let end = starts.get(position + 1).copied().unwrap_or(text.len());
        let option = text[start + 2..end].trim();
        if option.is_empty() {
            continue;
        }
        let (name, value) = match option.split_once('=') {
            Some((name, value)) => (name.to_owned(), value.to_owned()),
            None => match option.strip_prefix("no-") {
                Some(name) => (name.to_owned(), "no".to_owned()),
                None => (option.to_owned(), "yes".to_owned()),
            },
        };
        options.push((name, value));
    }
    options
}

/// The label of the filter that turns a rotated video upright, so it can be replaced on its own.
const UPRIGHT_FILTER_LABEL: &str = "@rsimgv-upright";

/// The label of the filter that makes the video's pixels square while the backdrop shader draws the picture.
const SQUARE_FILTER_LABEL: &str = "@rsimgv-square";

/// Stretches the picture by the sample aspect ratio, so its size is its shape. The backdrop shader fits the picture by the size
/// of the frame, as the output is the whole area and libmpv's own fitting by the video's aspect is off, so it would draw
/// a video with non-square pixels, or one the output aspect was set for, in the shape it was coded in.
const SQUARE_FILTER: &str = "@rsimgv-square:lavfi=[scale=trunc(iw*sar/2)*2:ih,setsar=1]";

/// The label of the filter that turns and mirrors the video as the user asked.
const ORIENTATION_FILTER_LABEL: &str = "@rsimgv-orientation";

/// The label of the filter that crops a window of the video out to zoom in on it.
const ZOOM_FILTER_LABEL: &str = "@rsimgv-zoom";

/// The filter that turns upright a video stored `rotation` degrees clockwise of how it should be shown, if it needs
/// one.
fn upright_filter(rotation: i64) -> Option<String> {
    let graph = match rotation.rem_euclid(360) {
        0 => return None,
        90 => "transpose=clock".to_owned(),
        180 => "hflip,vflip".to_owned(),
        270 => "transpose=cclock".to_owned(),
        angle => {
            let radians = (angle as f64).to_radians();
            format!("rotate={radians:.6}:ow=rotw({radians:.6}):oh=roth({radians:.6})")
        }
    };
    Some(format!("{UPRIGHT_FILTER_LABEL}:lavfi=[{graph}]"))
}

/// The filters that go first in the chain, as one list for `vf pre`, which puts them in the order given: the upright filter, then
/// the detector, then the crop, so the detector and the crop see the video as it is shown. `None` when there are none.
fn front_filters(rotation: i64, detector: bool, crop: Option<CropRect>, aspect: Option<&str>) -> Option<String> {
    let filters: Vec<String> = [
        upright_filter(rotation),
        detector.then(framing::detector_filter),
        crop.map(framing::crop_filter),
        aspect.map(str::to_owned),
    ]
    .into_iter()
    .flatten()
    .collect();
    (!filters.is_empty()).then(|| filters.join(","))
}

/// A captured frame: its size, the bytes from one row to the next, and its pixels.
pub struct Frame {
    pub width: i32,
    pub height: i32,
    pub stride: usize,
    pub pixels: Vec<u8>,
}

impl std::fmt::Debug for Frame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Frame").field("width", &self.width).field("height", &self.height).field("stride", &self.stride).field("pixels", &self.pixels.len()).finish()
    }
}

/// The frame in a `screenshot-raw` result: a map with `w`, `h`, `stride` and the `data` bytes.
///
/// # Safety
/// `node` must be a result libmpv filled in and has not freed.
unsafe fn read_frame(node: &sys::mpv_node) -> Result<Frame, String> {
    if node.format != sys::MPV_FORMAT_NODE_MAP {
        return Err("mpv did not return a frame".to_owned());
    }
    let (mut width, mut height, mut stride, mut pixels) = (None, None, None, None);
    // SAFETY: a node map holds `num` keys and values, valid while the node is.
    unsafe {
        let list = &*node.u.list;
        for index in 0..list.num.max(0) as usize {
            let key = CStr::from_ptr(*list.keys.add(index)).to_string_lossy();
            let value = &*list.values.add(index);
            match (key.as_ref(), value.format) {
                ("w", sys::MPV_FORMAT_INT64) => width = Some(value.u.int64),
                ("h", sys::MPV_FORMAT_INT64) => height = Some(value.u.int64),
                ("stride", sys::MPV_FORMAT_INT64) => stride = Some(value.u.int64),
                ("data", sys::MPV_FORMAT_BYTE_ARRAY) => {
                    let bytes = &*value.u.ba;
                    pixels = Some(std::slice::from_raw_parts(bytes.data as *const u8, bytes.size).to_vec());
                }
                _ => {}
            }
        }
    }
    // The dimensions come from libmpv, so none of the arithmetic on them is trusted unchecked: a stride below a
    // row stride, or a product that overflows, would otherwise read nonsense or wrap to a passing length check.
    let incomplete = || Err("mpv returned an incomplete frame".to_owned());
    let (Some(width), Some(height), Some(stride), Some(pixels)) = (width, height, stride, pixels) else {
        return incomplete();
    };
    if width <= 0 || height <= 0 || stride <= 0 {
        return incomplete();
    }
    let Some(row) = width.checked_mul(4) else { return incomplete() };
    if stride < row {
        return incomplete();
    }
    let (Ok(width), Ok(height), Ok(stride)) = (i32::try_from(width), i32::try_from(height), usize::try_from(stride)) else {
        return incomplete();
    };
    let Some(needed) = (usize::try_from(height).ok()).and_then(|height| stride.checked_mul(height)) else {
        return incomplete();
    };
    if pixels.len() < needed {
        return incomplete();
    }
    Ok(Frame { width, height, stride, pixels })
}

/// The crop in the metadata the cropdetect filter reports: a map of `lavfi.cropdetect.w`, `.h`, `.x` and `.y`, as text.
///
/// # Safety
/// `node` must be a result libmpv filled in and has not freed.
unsafe fn read_crop(node: &sys::mpv_node) -> Option<CropRect> {
    if node.format != sys::MPV_FORMAT_NODE_MAP {
        return None;
    }
    let (mut width, mut height, mut left, mut top) = (None, None, None, None);
    // SAFETY: a node map holds `num` keys and values, valid while the node is.
    unsafe {
        let list = &*node.u.list;
        for index in 0..list.num.max(0) as usize {
            let key = CStr::from_ptr(*list.keys.add(index)).to_string_lossy();
            let value = &*list.values.add(index);
            if value.format != sys::MPV_FORMAT_STRING || value.u.string.is_null() {
                continue;
            }
            let number = CStr::from_ptr(value.u.string).to_string_lossy().trim().parse::<i32>().ok();
            match key.as_ref() {
                "lavfi.cropdetect.w" => width = number,
                "lavfi.cropdetect.h" => height = number,
                "lavfi.cropdetect.x" => left = number,
                "lavfi.cropdetect.y" => top = number,
                _ => {}
            }
        }
    }
    Some(CropRect { width: width?, height: height?, left: left?, top: top? }).filter(|rect| rect.width > 0 && rect.height > 0)
}

/// libmpv's node-array format, for the chapter list. Not declared in `sys` beside the other formats.
const MPV_FORMAT_NODE_ARRAY: c_int = 7;

/// The most chapters read from one list, however many the container claims: a bound against a corrupt count
/// turning into an unbounded walk over libmpv's list.
const MAX_CHAPTERS: usize = 10_000;

/// The chapters in a `chapter-list` node: an array of maps with a `time` in seconds and a `title` that may be
/// missing. Entries without a finite time are skipped, in order.
///
/// # Safety
/// `node` must be a result libmpv filled in and has not freed.
unsafe fn read_chapters(node: &sys::mpv_node) -> Vec<Chapter> {
    if node.format != MPV_FORMAT_NODE_ARRAY || node.u.list.is_null() {
        return Vec::new();
    }
    let mut chapters = Vec::new();
    // SAFETY: an array holds `num` values, and each map entry `num` keys and values, valid while the node is.
    unsafe {
        let list = &*node.u.list;
        if list.values.is_null() {
            return chapters;
        }
        for entry in (0..list.num.max(0) as usize).take(MAX_CHAPTERS) {
            let entry = &*list.values.add(entry);
            if entry.format != sys::MPV_FORMAT_NODE_MAP || entry.u.list.is_null() {
                continue;
            }
            let map = &*entry.u.list;
            if map.keys.is_null() || map.values.is_null() {
                continue;
            }
            let (mut seconds, mut title) = (None, String::new());
            for field in 0..map.num.max(0) as usize {
                let key = *map.keys.add(field);
                if key.is_null() {
                    continue;
                }
                let key = CStr::from_ptr(key).to_string_lossy();
                let value = &*map.values.add(field);
                match (key.as_ref(), value.format) {
                    ("time", sys::MPV_FORMAT_DOUBLE) => seconds = Some(value.u.double_),
                    ("time", sys::MPV_FORMAT_INT64) => seconds = Some(value.u.int64 as f64),
                    ("title", sys::MPV_FORMAT_STRING) if !value.u.string.is_null() => {
                        title = CStr::from_ptr(value.u.string).to_string_lossy().into_owned();
                    }
                    _ => {}
                }
            }
            if let Some(seconds) = seconds.filter(|seconds| seconds.is_finite()) {
                chapters.push(Chapter { start: (seconds * 1_000_000.0).round() as i64, title });
            }
        }
    }
    chapters
}

/// The number the next player is given as its id.
static NEXT_PLAYER_ID: AtomicU64 = AtomicU64::new(1);

/// The display filters in a player's chain when its full frame was asked for, as `Player::suspend_display_filters`
/// remembered them.
struct SavedFilters {
    detector: bool,
    crop: Option<CropRect>,
    aspect: Option<String>,
    orientation: Orientation,
    zoom: Zoom,
    interpolation: Option<(String, String)>,
    backdrop: Option<(framing::Backdrop, f64)>,
}

/// A libmpv player with a software or OpenGL render context.
pub struct Player {
    /// Tells this player from the ones before and after it.
    id: u64,
    handle: *mut sys::mpv_handle,
    render: *mut sys::mpv_render_context,
    /// The context it renders with, if it uses OpenGL, and the backdrop drawn by a shader: what it was made for, and its file.
    gl: Option<gtk::gdk::GLContext>,
    gl_backdrop: RefCell<Option<(framing::Backdrop, f64, std::path::PathBuf)>>,
    /// The thread that renders frames, once `start_renderer` has started it.
    renderer: Option<RenderThread>,
    /// The callback handed to libmpv, freed once it is gone.
    wakeup: Option<*mut Wakeup>,
    /// The rotation, in degrees, that the upright filter now undoes.
    rotation: Cell<i64>,
    /// The turn and mirror the user gave the video, which the orientation filter applies.
    orientation: Cell<Orientation>,
    /// How far the video is zoomed in, and where, which the zoom filter applies.
    zoom: Cell<Zoom>,
    /// The label and filter that `set_interpolation_filter` last put in the chain, so it can be taken out and put
    /// back by label.
    interpolation: std::cell::RefCell<Option<(String, String)>>,
    /// The display filters `suspend_display_filters` took out for a full-frame capture, to put back on
    /// `restore_display_filters`. `None` when nothing is suspended.
    saved_filters: RefCell<Option<SavedFilters>>,
    /// The crop filter and the detector that finds where to crop, and the aspect filter after the crop, that
    /// `set_framing_filters` put in the chain.
    crop: Cell<Option<CropRect>>,
    detector: Cell<bool>,
    aspect: RefCell<Option<String>>,
    /// Whether frames may be rendered, and how many times the output has been found rotated since the video was reconfigured.
    gate: Arc<RenderGate>,
    rotation_checks: Cell<u32>,
    /// Whether this player listens on the window's IPC socket, which it removes when it goes.
    ipc: bool,
    /// The `(device, inode)` of the IPC socket file this player bound, recorded when it started listening, so
    /// dropping it unlinks the path only while the file there is still its own (see `should_unlink_socket`).
    ipc_socket: Option<(u64, u64)>,
}

impl Player {
    /// A player set up to play without a window of its own, rendering with `gl` if it is given and otherwise into memory, with
    /// the mpv command line options in `extra` applied over rsimgv's own. Options that would give it a window are left out.
    pub fn new(extra: &str, gl: Option<gtk::gdk::GLContext>) -> Result<Self, String> {
        Self::with_ipc(extra, gl, true)
    }

    /// A player for a browse view's video preview, which does not listen for commands on an IPC socket: the window's
    /// player already has it. Otherwise it is made as `new` makes one.
    pub fn new_preview(extra: &str, gl: Option<gtk::gdk::GLContext>) -> Result<Self, String> {
        Self::with_ipc(extra, gl, false)
    }

    fn with_ipc(extra: &str, gl: Option<gtk::gdk::GLContext>, ipc: bool) -> Result<Self, String> {
        // SAFETY: plain libmpv calls on a handle this function owns until it is returned.
        unsafe {
            // The C numeric locale libmpv needs is set once in `main` (see `use_c_numeric_locale`).
            let handle = sys::mpv_create();
            if handle.is_null() {
                return Err("could not create the mpv player".to_owned());
            }
            let mut player = Self { id: NEXT_PLAYER_ID.fetch_add(1, Ordering::Relaxed), handle, render: std::ptr::null_mut(), gl, gl_backdrop: RefCell::default(), renderer: None, wakeup: None, rotation: Cell::new(0), orientation: Cell::new(Orientation::default()), zoom: Cell::new(Zoom::default()), interpolation: Default::default(), saved_filters: RefCell::default(), crop: Cell::new(None), detector: Cell::new(false), aspect: RefCell::default(), gate: Arc::default(), rotation_checks: Cell::new(0), ipc, ipc_socket: None };
            for (name, value) in [
                ("vo", "libmpv"),
                // The software renderer has no way to share a hardware decoder's surfaces, and the turn, crop and interpolation
                // filters run on the CPU whichever renderer is used and fail on them, so decoding in hardware means copying each
                // frame back to memory. `auto-safe` would try the decoders that cannot copy first, and fall back to the CPU.
                ("hwdec", "auto-copy-safe"),
                ("keep-open", "yes"),
                ("idle", "yes"),
                ("terminal", "no"),
                ("input-default-bindings", "no"),
                ("osc", "no"),
                ("ytdl", "no"),
                // The OSD keeps its size in device pixels, so resizing the window does not change it.
                ("osd-scale-by-window", "no"),
                // The volume goes up to 200%; mpv stops at 130% unless it is told otherwise.
                ("volume-max", "200"),
                // Rendering does not wait for a frame's display time, which libmpv does for up to this long a frame. A frame is
                // shown when it is rendered.
                ("video-timing-offset", "0"),
                // The software renderer scales on the CPU, where the default lanczos costs a lot for a frame that is scaled to
                // the size shown. Bicubic is much cheaper and hard to tell apart from it at the sizes a video is shown.
                ("zimg-scaler", "bicubic"),
                ("sws-scaler", "bicubic"),
            ] {
                player.set_option(name, value)?;
            }
            if player.gl.is_some() {
                // The backdrop shader mixes the scaled picture with a copy that is not in linear light, so the picture must not
                // be either.
                player.set_option("linear-downscaling", "no")?;
                // Upscaling is in linear light by default too, for sigmoidizing, and it would brighten the backdrop.
                player.set_option("sigmoid-upscaling", "no")?;
            }
            // Other programs can drive the player through mpv's JSON IPC on this socket, unless the user's
            // options name another. A preview player leaves the socket to the window's player.
            if ipc {
                let socket = ipc_socket_path();
                if let Err(err) = player.set_option("input-ipc-server", &socket.to_string_lossy()) {
                    eprintln!("rsimgv: mpv: could not open the IPC socket {}: {err}", socket.display());
                }
            }
            player.set_option("config-dir", &config_dir().to_string_lossy())?;
            for (name, value) in parse_options(extra) {
                if EMBEDDING_OPTIONS.contains(&name.as_str()) {
                    continue;
                }
                if let Err(err) = player.set_option(&name, &value) {
                    eprintln!("rsimgv: mpv: could not set --{name}={value}: {err}");
                }
            }
            check(sys::mpv_initialize(handle))?;
            // The IPC socket is bound by initializing, so record which file it made: a later player binds the same
            // path with a new file, and this one must not unlink that player's socket when it goes.
            if ipc {
                player.ipc_socket = socket_identity(&ipc_socket_path());
            }
            // libmpv's output claims it can rotate, so frames reach it still marked as rotated, but its software
            // renderer cannot: a quarter turn makes it crop past the frame, which aborts the whole process. Set
            // after initializing, so neither the user's options nor mpv.conf can undo it. `set_rotation` turns the
            // video upright with a filter instead.
            player.set_option("video-rotate", "no")?;
            // If rotation is asked for anyway, through IPC or a changed mpv.conf, rendering waits until it is off again.
            player.observe(OBSERVE_ROTATION, "video-out-params/rotate", sys::MPV_FORMAT_INT64);

            if let Some(gl) = &player.gl {
                gl::create_render_context(&mut player.render, handle, gl)?;
                return Ok(player);
            }
            let api = CString::new("sw").expect("no nul");
            let mut params = [
                sys::mpv_render_param { type_: sys::MPV_RENDER_PARAM_API_TYPE, data: api.as_ptr() as *mut c_void },
                sys::mpv_render_param { type_: sys::MPV_RENDER_PARAM_INVALID, data: std::ptr::null_mut() },
            ];
            check(sys::mpv_render_context_create(&mut player.render, handle, params.as_mut_ptr()))?;
            Ok(player)
        }
    }

    fn set_option(&self, name: &str, value: &str) -> Result<(), String> {
        let (name, value) = (CString::new(name).map_err(|e| e.to_string())?, CString::new(value).map_err(|e| e.to_string())?);
        // SAFETY: the handle is live and the strings outlive the call.
        check(unsafe { sys::mpv_set_option_string(self.handle, name.as_ptr(), value.as_ptr()) })
    }

    /// Runs a command, such as `["loadfile", path]`, without waiting for it.
    pub fn command(&self, args: &[&str]) -> Result<(), String> {
        let args: Vec<CString> = args.iter().map(|arg| CString::new(*arg).map_err(|e| e.to_string())).collect::<Result<_, _>>()?;
        let mut pointers: Vec<*const c_char> = args.iter().map(|arg| arg.as_ptr()).chain(std::iter::once(std::ptr::null())).collect();
        // SAFETY: a null-terminated array of strings that outlive the call.
        check(unsafe { sys::mpv_command_async(self.handle, 0, pointers.as_mut_ptr()) })
    }

    /// Turns upright a video stored `rotation` degrees clockwise of how it should be shown.
    pub fn set_rotation(&self, rotation: i64) {
        if self.rotation.replace(rotation) == rotation {
            return;
        }
        self.rebuild_front_filters();
        // The frame shown already passed the filters, and a paused video would stay that way, so it is decoded again.
        let _ = self.command(&["seek", "0", "relative+exact"]);
    }

    /// Turns and mirrors the video as `orientation` says, after the upright filter, which has made it upright.
    pub fn set_orientation(&self, orientation: Orientation) {
        if self.orientation.replace(orientation) == orientation {
            return;
        }
        self.rebuild_back_filters();
    }

    /// Zooms in on the video as `zoom` says, or shows all of it again. The zoom is of the picture as it is shown, so it
    /// comes after the crop, the aspect and the turn.
    pub fn set_zoom(&self, zoom: Zoom) {
        let zoom = zoom.clamped();
        if self.zoom.replace(zoom) == zoom {
            return;
        }
        self.rebuild_back_filters();
    }

    /// Puts the orientation filter, then the zoom filter, after the crop and the aspect filter that `rebuild_front_filters`
    /// puts first, in place of any before. Both are put back whenever either changes, so the zoom always comes last of them
    /// and its window is of the picture as turned.
    fn rebuild_back_filters(&self) {
        let labels = [ORIENTATION_FILTER_LABEL, ZOOM_FILTER_LABEL].join(",");
        if let Err(err) = self.command(&["vf", "remove", &labels]) {
            eprintln!("rsimgv: mpv: could not remove {labels}: {err}");
        }
        let filters = [(ORIENTATION_FILTER_LABEL, self.orientation.get().filter_graph()), (ZOOM_FILTER_LABEL, self.zoom.get().filter_graph())];
        for (label, graph) in filters {
            let Some(graph) = graph else { continue };
            if let Err(err) = self.command(&["vf", "add", &format!("{label}:lavfi=[{graph}]")]) {
                eprintln!("rsimgv: mpv: could not add {label}: {err}");
            }
        }
        // The frame shown already passed the filters, and a paused video would stay that way, so it is decoded again.
        let _ = self.command(&["seek", "0", "relative+exact"]);
    }

    /// Puts `filter`, which is labelled `label`, after the other video filters in place of the one put there before, or
    /// takes that one out when it is `None`. The upright filter and those from the user's options stay. Nothing happens
    /// if it is there already, as changing the chain holds up the video.
    pub fn set_interpolation_filter(&self, label: &str, filter: Option<&str>) -> Result<(), String> {
        if self.interpolation.borrow().as_ref().map(|(_, put)| put.as_str()) == filter {
            return Ok(());
        }
        if let Some((put_label, _)) = self.interpolation.borrow().clone() {
            self.command(&["vf", "remove", &put_label])?;
        }
        if let Some(filter) = filter {
            self.command(&["vf", "add", filter])?;
        }
        self.interpolation.replace(filter.map(|filter| (label.to_owned(), filter.to_owned())));
        Ok(())
    }

    /// Takes rsimgv's own display filters out of the chain, so the next frame is the whole video as it is
    /// decoded and turned upright: no crop, aspect or detector, no turn or mirror, no zoom, no interpolation
    /// and no backdrop square-up. The upright filter stays, and filters from the user's own mpv options stay.
    /// The filters in the chain now are remembered for `restore_display_filters`; suspending twice keeps the
    /// first memory. The frame is decoded again, as a filter change leaves a paused video showing the old one.
    pub fn suspend_display_filters(&self) {
        if self.saved_filters.borrow().is_some() {
            return;
        }
        let backdrop = self.gl_backdrop.borrow().as_ref().map(|(backdrop, scale, _)| (*backdrop, *scale));
        let interpolation = self.interpolation.borrow().clone();
        *self.saved_filters.borrow_mut() = Some(SavedFilters {
            detector: self.detector.get(),
            crop: self.crop.get(),
            aspect: self.aspect.borrow().clone(),
            orientation: self.orientation.get(),
            zoom: self.zoom.get(),
            interpolation: interpolation.clone(),
            backdrop,
        });
        self.detector.set(false);
        self.crop.set(None);
        self.aspect.replace(None);
        self.rebuild_front_filters();
        self.orientation.set(Orientation::default());
        self.zoom.set(Zoom::default());
        self.rebuild_back_filters();
        if let Some((label, _)) = &interpolation {
            if let Err(err) = self.command(&["vf", "remove", label]) {
                eprintln!("rsimgv: mpv: could not take the interpolation filter out: {err}");
            }
        }
        self.interpolation.take();
        if backdrop.is_some() {
            self.set_gl_backdrop(None, 1.0);
        }
    }

    /// Puts the display filters `suspend_display_filters` took out for a full-frame capture back in the chain,
    /// in place of the full frame's. Nothing happens when nothing is suspended.
    pub fn restore_display_filters(&self) {
        let Some(saved) = self.saved_filters.borrow_mut().take() else { return };
        self.detector.set(saved.detector);
        self.crop.set(saved.crop);
        self.aspect.replace(saved.aspect);
        self.rebuild_front_filters();
        self.orientation.set(saved.orientation);
        self.zoom.set(saved.zoom);
        self.rebuild_back_filters();
        if let Some((label, filter)) = &saved.interpolation {
            if self.interpolation.borrow().is_none() {
                if let Err(err) = self.command(&["vf", "add", filter]) {
                    eprintln!("rsimgv: mpv: could not put the interpolation filter back: {err}");
                }
                self.interpolation.replace(Some((label.clone(), filter.clone())));
            }
        }
        if let Some((backdrop, scale)) = saved.backdrop {
            self.set_gl_backdrop(Some(backdrop), scale);
        }
    }

    /// Sets the filters that frame the video: the detector that finds the picture, the crop to `crop`, and the aspect filter
    /// after it. The upright filter stays first, so the detector and the crop see the video as it is shown. A change holds
    /// up the video, so nothing happens for what is already in the chain.
    pub fn set_framing_filters(&self, detector: bool, crop: Option<CropRect>, aspect: Option<String>) {
        let detector_changed = self.detector.replace(detector) != detector;
        let crop_changed = self.crop.replace(crop) != crop;
        let aspect_changed = *self.aspect.borrow() != aspect;
        if !(detector_changed || crop_changed || aspect_changed) {
            return;
        }
        self.crop.set(crop);
        self.aspect.replace(aspect);
        self.rebuild_front_filters();
        // The frame shown already passed the filters, and a paused video would stay that way, so it is decoded again.
        if self.get_flag("pause") == Some(true) {
            let _ = self.command(&["seek", "0", "relative+exact"]);
        }
    }

    /// Puts the upright filter, the detector and the crop first in the chain, in that order, in place of any before, with one
    /// command to take the old ones out and one to put the new ones in. The filters from the user's options and SVP stay.
    fn rebuild_front_filters(&self) {
        // Removing a label that is not in the chain does nothing.
        let labels = [
            UPRIGHT_FILTER_LABEL.to_owned(),
            format!("@{}", framing::DETECTOR_LABEL),
            format!("@{}", framing::CROP_LABEL),
            format!("@{}", framing::ASPECT_LABEL),
        ]
        .join(",");
        if let Err(err) = self.command(&["vf", "remove", &labels]) {
            eprintln!("rsimgv: mpv: could not remove {labels}: {err}");
        }
        let aspect = self.aspect.borrow();
        if let Some(filters) = front_filters(self.rotation.get(), self.detector.get(), self.crop.get(), aspect.as_deref()) {
            if let Err(err) = self.command(&["vf", "pre", &filters]) {
                eprintln!("rsimgv: mpv: could not add the filters: {err}");
            }
        }
    }

    /// Asks for what the cropdetect filter last found, which comes back as `Event::Crop`. It is asked for without waiting, as
    /// the answer is the mpv core's to give.
    pub fn request_detected_crop(&self) {
        let Ok(name) = CString::new(format!("vf-metadata/{}", framing::DETECTOR_LABEL)) else { return };
        // SAFETY: the handle is live; libmpv copies the name.
        let code = unsafe { sys::mpv_get_property_async(self.handle, REPLY_CROP, name.as_ptr(), sys::MPV_FORMAT_NODE) };
        if code < 0 {
            eprintln!("rsimgv: mpv: could not ask for the detected crop: {}", error_text(code));
        }
    }

    /// The size of the video as decoded and turned upright, before any crop, if it is known.
    pub fn source_size(&self) -> Option<(i32, i32)> {
        // Reject out-of-range or empty sizes rather than truncating them with a cast.
        let width = i32::try_from(self.get_i64("video-params/w")?).ok().filter(|width| *width > 0)?;
        let height = i32::try_from(self.get_i64("video-params/h")?).ok().filter(|height| *height > 0)?;
        Some(if self.rotation.get().rem_euclid(180) == 90 { (height, width) } else { (width, height) })
    }

    pub fn get_flag(&self, name: &str) -> Option<bool> {
        let name = CString::new(name).ok()?;
        let mut value: c_int = 0;
        // SAFETY: a flag is written into `value`.
        let code = unsafe { sys::mpv_get_property(self.handle, name.as_ptr(), sys::MPV_FORMAT_FLAG, &mut value as *mut c_int as *mut c_void) };
        (code >= 0).then_some(value != 0)
    }

    /// Asks for the video's current frame, at its own size, as mpv's `screenshot-raw` command captures it,
    /// with subtitles as they are shown. The frame comes back as `Event::Screenshot`. Asking without waiting
    /// matters: the synchronous form waits for the core on the calling thread, and the core cannot finish a
    /// capture taken just after a seek until the events of that seek have been read and the frame after it
    /// rendered, which is that same thread's work, so the wait never ended and the application froze.
    pub fn screenshot_async(&self) -> Result<(), String> {
        let args: Vec<CString> = ["screenshot-raw", "subtitles", "bgra"].iter().map(|arg| CString::new(*arg).expect("no nul")).collect();
        let mut pointers: Vec<*const c_char> = args.iter().map(|arg| arg.as_ptr()).chain(std::iter::once(std::ptr::null())).collect();
        // SAFETY: a null-terminated array of strings that outlive the call, as in `command`.
        check(unsafe { sys::mpv_command_async(self.handle, REPLY_SCREENSHOT, pointers.as_mut_ptr()) })
    }

    pub fn set_flag(&self, name: &str, value: bool) {
        let mut flag: c_int = value.into();
        self.set_property(name, sys::MPV_FORMAT_FLAG, &mut flag as *mut c_int as *mut c_void);
    }

    pub fn set_double(&self, name: &str, value: f64) {
        let mut value = value;
        self.set_property(name, sys::MPV_FORMAT_DOUBLE, &mut value as *mut f64 as *mut c_void);
    }

    pub fn set_string(&self, name: &str, value: &str) {
        let Ok(value) = CString::new(value) else { return };
        let mut pointer = value.as_ptr();
        self.set_property(name, sys::MPV_FORMAT_STRING, &mut pointer as *mut *const c_char as *mut c_void);
    }

    fn set_property(&self, name: &str, format: c_int, data: *mut c_void) {
        let Ok(name) = CString::new(name) else { return };
        // SAFETY: `data` points at a value of `format` that libmpv copies before returning.
        let code = unsafe { sys::mpv_set_property_async(self.handle, 0, name.as_ptr(), format, data) };
        if code < 0 {
            eprintln!("rsimgv: mpv: could not set {}: {}", name.to_string_lossy(), error_text(code));
        }
    }

    pub fn get_double(&self, name: &str) -> Option<f64> {
        let name = CString::new(name).ok()?;
        let mut value = 0.0_f64;
        // SAFETY: a double is written into `value`.
        let code = unsafe { sys::mpv_get_property(self.handle, name.as_ptr(), sys::MPV_FORMAT_DOUBLE, &mut value as *mut f64 as *mut c_void) };
        (code >= 0).then_some(value)
    }

    /// The chapters of the file loaded, in order, as the container lists them.
    pub fn chapters(&self) -> Vec<Chapter> {
        // One property read for the whole list, instead of two synchronous reads per chapter.
        let Ok(name) = CString::new("chapter-list") else { return Vec::new() };
        // SAFETY: the node is filled in by libmpv, read while it is valid, and freed once read.
        unsafe {
            let mut node: sys::mpv_node = std::mem::zeroed();
            if sys::mpv_get_property(self.handle, name.as_ptr(), sys::MPV_FORMAT_NODE, &mut node as *mut _ as *mut c_void) < 0 {
                return Vec::new();
            }
            let chapters = read_chapters(&node);
            sys::mpv_free_node_contents(&mut node);
            chapters
        }
    }

    pub fn get_i64(&self, name: &str) -> Option<i64> {
        let name = CString::new(name).ok()?;
        let mut value = 0_i64;
        // SAFETY: an int64 is written into `value`.
        let code = unsafe { sys::mpv_get_property(self.handle, name.as_ptr(), sys::MPV_FORMAT_INT64, &mut value as *mut i64 as *mut c_void) };
        (code >= 0).then_some(value)
    }

    /// Reports changes to `name` as `Event::Double` with `id`.
    pub fn observe_double(&self, id: u64, name: &str) {
        self.observe(id, name, sys::MPV_FORMAT_DOUBLE);
    }

    /// Reports changes to `name` as `Event::Flag` with `id`.
    pub fn observe_flag(&self, id: u64, name: &str) {
        self.observe(id, name, sys::MPV_FORMAT_FLAG);
    }

    fn observe(&self, id: u64, name: &str, format: c_int) {
        let Ok(name) = CString::new(name) else { return };
        // SAFETY: the handle is live; libmpv copies the name.
        unsafe { sys::mpv_observe_property(self.handle, id, name.as_ptr(), format) };
    }

    /// The next waiting event, or `None` once there are none. Frames are not rendered while there are events to read, so the
    /// caller reads them all.
    pub fn next_event(&self) -> Option<Event> {
        let event = self.read_event();
        match event {
            Some(event) => Some(event),
            None => {
                // None are waiting. A wakeup may bring one in before the gate is opened, so snapshot its
                // generation before looking again, and only open the gate (by catching `events_drained` up to
                // the snapshot) once that second look also finds none. A wakeup landing after the snapshot
                // bumps the generation past the snapshot, so the gate stays shut — never open with a
                // reconfiguration still unread, whose frame the rotation guard exists to hold back — and the
                // wakeup's own drain catches the gate up. A wakeup landing before the second look leaves its
                // event for that look to find, and nothing is caught up.
                let generation = self.gate.events_generation.load(Ordering::Acquire);
                match self.read_event() {
                    Some(event) => Some(event),
                    None => {
                        self.gate.events_drained.store(generation, Ordering::Release);
                        None
                    }
                }
            }
        }
    }

    /// Asks, without waiting, whether the output is rotated; the reply is `rotation_replied`.
    fn request_rotation(&self) {
        let name = c"video-out-params/rotate";
        // SAFETY: the handle is live; libmpv copies the name.
        let code = unsafe { sys::mpv_get_property_async(self.handle, REPLY_ROTATION, name.as_ptr(), sys::MPV_FORMAT_INT64) };
        if code < 0 {
            eprintln!("rsimgv: mpv: could not ask whether the output is rotated: {}", error_text(code));
            // Without an answer nothing could be confirmed, so rendering stops here.
        }
    }

    /// The video was reconfigured, or its output rotation changed to `rotate`: no frame is rendered until a check made after
    /// this finds the output not rotated. The reply cannot be older than the change, as mpv answers in the order it was asked.
    fn rotation_unconfirmed(&self, rotate: Option<i64>) {
        self.gate.rotation_unconfirmed.store(true, Ordering::Release);
        self.rotation_checks.set(0);
        if rotate.is_some_and(|rotate| rotate != 0) {
            self.set_string("video-rotate", "no");
        }
        self.request_rotation();
    }

    /// The reply to `request_rotation`, `None` when the output has no rotation to report, such as with no video.
    fn rotation_replied(&self, rotate: Option<i64>) {
        if rotate.is_some_and(|rotate| rotate != 0) {
            let checks = self.rotation_checks.get() + 1;
            self.rotation_checks.set(checks);
            if checks > ROTATION_RETRIES {
                eprintln!("rsimgv: mpv: the output stays rotated, which the software renderer cannot draw; not rendering");
                return;
            }
            self.set_string("video-rotate", "no");
            self.request_rotation();
            return;
        }
        self.gate.rotation_unconfirmed.store(false, Ordering::Release);
    }

    fn read_event(&self) -> Option<Event> {
        // SAFETY: the event is valid until the next call, and is read fully before then.
        unsafe {
            let event = &*sys::mpv_wait_event(self.handle, 0.0);
            Some(match event.event_id {
                sys::MPV_EVENT_NONE => return None,
                sys::MPV_EVENT_SHUTDOWN => Event::Shutdown,
                sys::MPV_EVENT_FILE_LOADED => Event::FileLoaded,
                sys::MPV_EVENT_PLAYBACK_RESTART => Event::PlaybackRestart,
                sys::MPV_EVENT_VIDEO_RECONFIG => {
                    self.rotation_unconfirmed(None);
                    Event::VideoReconfig
                }
                sys::MPV_EVENT_GET_PROPERTY_REPLY if event.reply_userdata == REPLY_ROTATION => {
                    let property = &*(event.data as *const sys::mpv_event_property);
                    let rotate = (event.error >= 0 && property.format == sys::MPV_FORMAT_INT64 && !property.data.is_null()).then(|| *(property.data as *const i64));
                    self.rotation_replied(rotate);
                    Event::Other
                }
                sys::MPV_EVENT_GET_PROPERTY_REPLY if event.reply_userdata == REPLY_CROP => {
                    let property = &*(event.data as *const sys::mpv_event_property);
                    let found = (event.error >= 0 && property.format == sys::MPV_FORMAT_NODE && !property.data.is_null())
                        .then(|| read_crop(&*(property.data as *const sys::mpv_node)))
                        .flatten();
                    Event::Crop(found)
                }
                sys::MPV_EVENT_COMMAND_REPLY if event.reply_userdata == REPLY_SCREENSHOT => {
                    let mut node = std::ptr::read(&(*(event.data as *const sys::mpv_event_command)).result);
                    let frame = if event.error >= 0 {
                        let frame = read_frame(&node);
                        sys::mpv_free_node_contents(&mut node);
                        frame
                    } else {
                        Err(error_text(event.error))
                    };
                    Event::Screenshot(frame)
                }
                sys::MPV_EVENT_END_FILE => {
                    let end = &*(event.data as *const sys::mpv_event_end_file);
                    let error = (end.reason == sys::MPV_END_FILE_REASON_ERROR).then(|| error_text(end.error));
                    Event::EndFile { error }
                }
                sys::MPV_EVENT_PROPERTY_CHANGE => {
                    let property = &*(event.data as *const sys::mpv_event_property);
                    let id = event.reply_userdata;
                    if id == OBSERVE_ROTATION {
                        if property.format == sys::MPV_FORMAT_INT64 && !property.data.is_null() {
                            self.rotation_unconfirmed(Some(*(property.data as *const i64)));
                        }
                        return Some(Event::Other);
                    }
                    match property.format {
                        sys::MPV_FORMAT_DOUBLE => Event::Double(id, Some(*(property.data as *const f64))),
                        sys::MPV_FORMAT_FLAG => Event::Flag(id, Some(*(property.data as *const c_int) != 0)),
                        // Without a value, the property's kind is unknown; it is reported as having none.
                        _ => Event::Double(id, None),
                    }
                }
                _ => Event::Other,
            })
        }
    }

    /// Calls `callback`, from a libmpv thread, whenever events are waiting. Set once per player: the only call site
    /// (`stream::shared_player`) does so for each new player, and a second callback could not be freed safely while
    /// a call to the first might still be in flight on a libmpv thread, so the invariant is asserted here.
    pub fn set_wakeup(&mut self, callback: impl Fn() + Send + Sync + 'static) {
        debug_assert!(self.wakeup.is_none(), "the mpv wakeup callback is set once, when the player is made");
        let gate = self.gate.clone();
        let callback = move || {
            // Before the callback, so the drain it wakes cannot catch up past this wakeup (see `next_event`).
            gate.events_generation.fetch_add(1, Ordering::AcqRel);
            callback();
        };
        let data = Box::into_raw(Box::new(Box::new(callback) as Wakeup));
        // SAFETY: `data` stays alive until the player is dropped, after libmpv stops calling it.
        unsafe { sys::mpv_set_wakeup_callback(self.handle, Some(call_wakeup), data as *mut c_void) };
        if let Some(old) = self.wakeup.replace(data) {
            // SAFETY: libmpv no longer holds the old callback.
            drop(unsafe { Box::from_raw(old) });
        }
    }

    /// Starts rendering frames on a thread of its own, calling `deliver`, from that thread, with each. It renders at the size
    /// given to `render_at`.
    pub fn start_renderer(&mut self, deliver: impl Fn(RenderedFrame) + Send + 'static) {
        // A renderer from before goes first: joined while its thread may still be rendering with the context
        // the new one will use, or at once if that thread has already died (see `run` in `render`).
        if let Some(mut previous) = self.renderer.take() {
            previous.stop();
        }
        debug_assert!(self.renderer.is_none(), "the previous renderer was stopped and joined above");
        self.renderer = Some(RenderThread::start(self.render, self.gate.clone(), self.gl.clone().map(gl::SendContext), deliver));
    }

    /// Whether frames are rendered with OpenGL.
    pub fn uses_gl(&self) -> bool {
        self.gl.is_some()
    }

    /// Has libmpv draw `backdrop` round the picture at the display's `scale`, or stops it. The output is then the whole area, so
    /// the backdrop covers it at any size. The shader is written to a file of its own for each setting, as libmpv keeps what it
    /// read from a file name.
    pub fn set_gl_backdrop(&self, backdrop: Option<framing::Backdrop>, scale: f64) {
        let mut current = self.gl_backdrop.borrow_mut();
        if current.as_ref().map(|(backdrop, scale, _)| (*backdrop, *scale)) == backdrop.map(|backdrop| (backdrop, scale)) {
            return;
        }
        if let Some((_, _, old)) = current.take() {
            let _ = self.command(&["change-list", "glsl-shaders", "remove", &old.to_string_lossy()]);
            let _ = std::fs::remove_file(old);
            // Removing a label that is not in the chain does nothing.
            let _ = self.command(&["vf", "remove", SQUARE_FILTER_LABEL]);
        }
        self.set_flag("keepaspect", backdrop.is_none());
        let Some(backdrop) = backdrop else { return };
        static NEXT_SHADER: AtomicU64 = AtomicU64::new(1);
        let name = format!("rsimgv-backdrop-{:x}-{}.glsl", std::process::id(), NEXT_SHADER.fetch_add(1, Ordering::Relaxed));
        let path = gtk::glib::user_runtime_dir().join(name);
        if let Err(err) = std::fs::write(&path, framing::backdrop_shader(backdrop, scale)) {
            eprintln!("rsimgv: mpv: could not write the backdrop shader to {}: {err}", path.display());
            self.set_flag("keepaspect", true);
            return;
        }
        let _ = self.command(&["change-list", "glsl-shaders", "append", &path.to_string_lossy()]);
        if let Err(err) = self.command(&["vf", "add", SQUARE_FILTER]) {
            eprintln!("rsimgv: mpv: could not add {SQUARE_FILTER_LABEL}: {err}");
        }
        current.replace((backdrop, scale, path));
    }

    /// Renders the current frame at `width` by `height` now, and the frames after it at that size.
    pub fn render_at(&self, width: i32, height: i32) {
        if let Some(renderer) = &self.renderer {
            renderer.render_at(width, height);
        }
    }

    /// Tells the render thread that the events waiting have been read, which may let it render a frame it held back.
    pub fn wake_renderer(&self) {
        if let Some(renderer) = &self.renderer {
            renderer.wake();
        }
    }

    /// Tells this player from the ones before and after it.
    pub fn id(&self) -> u64 {
        self.id
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        // The render thread stops first, as nothing may render while the context is freed; then the render context goes before
        // the handle, as libmpv requires; then the callbacks, which libmpv no longer calls.
        if let Some(renderer) = &mut self.renderer {
            renderer.stop();
        }
        // SAFETY: as above.
        unsafe {
            if !self.render.is_null() {
                match &self.gl {
                    Some(gl) => gl::free_render_context(self.render, gl),
                    None => sys::mpv_render_context_free(self.render),
                }
            }
            if let Some((_, _, shader)) = self.gl_backdrop.take() {
                let _ = std::fs::remove_file(shader);
            }
            // The render thread's callback data goes with the context.
            self.renderer.take();
            sys::mpv_terminate_destroy(self.handle);
            // mpv removes its socket when it ends, unless it was stopped; the socket is not needed once it has ended.
            // Another window's player may have bound the same path since (with a new file), so unlink only while
            // the file there is still the one this player bound.
            if self.ipc && should_unlink_socket(self.ipc_socket, socket_identity(&ipc_socket_path())) {
                let _ = std::fs::remove_file(ipc_socket_path());
            }
            if let Some(callback) = self.wakeup.take() {
                drop(Box::from_raw(callback));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_are_split_at_each_dashed_name() {
        let options = parse_options("--no-quiet --hwdec=cuda-copy --sub-ass  --msg=a b--c --x=1 --empty=");
        let pairs: Vec<(&str, &str)> = options.iter().map(|(name, value)| (name.as_str(), value.as_str())).collect();
        assert_eq!(pairs, [("quiet", "no"), ("hwdec", "cuda-copy"), ("sub-ass", "yes"), ("msg", "a b--c"), ("x", "1"), ("empty", "")]);
    }

    #[test]
    fn the_front_filters_are_one_list_in_order() {
        assert_eq!(front_filters(0, false, None, None), None);
        let crop = CropRect { width: 404, height: 720, left: 438, top: 0 };
        assert_eq!(front_filters(0, false, Some(crop), None).as_deref(), Some("@rsimgv-crop:crop=w=404:h=720:x=438:y=0"));
        let aspect = framing::aspect_filter(1.333333);
        let all = front_filters(90, true, Some(crop), Some(&aspect)).unwrap();
        let (upright, detector, crop, aspect) =
            (all.find("@rsimgv-upright:"), all.find("@rsimgv-cropdetect:"), all.find("@rsimgv-crop:"), all.find("@rsimgv-aspect:"));
        assert!(upright < detector && detector < crop && crop < aspect && upright.is_some());
        assert_eq!(all.matches(",@rsimgv-").count(), 3, "the filters are separated by commas, and the one in brackets keeps its own");
    }

    #[test]
    fn a_player_unlinks_only_its_own_ipc_socket() {
        // Player A bound (1, 10), then player B bound the same path as (1, 11): dropping A must leave B's socket.
        assert!(!should_unlink_socket(Some((1, 10)), Some((1, 11))));
        // Still its own socket: it goes.
        assert!(should_unlink_socket(Some((1, 10)), Some((1, 10))));
        // Nothing recorded, or nothing there any more: nothing to unlink.
        assert!(!should_unlink_socket(None, Some((1, 10))));
        assert!(!should_unlink_socket(Some((1, 10)), None));
        assert!(!should_unlink_socket(None, None));
    }

    #[test]
    fn dead_config_subscribers_are_pruned_and_live_ones_kept() {
        let calls = Rc::new(Cell::new(0));
        let counted = Rc::clone(&calls);
        let mut subscribers: Vec<ConfigSubscriber> = vec![
            (1, Rc::new(|| true), Rc::new(move || counted.set(counted.get() + 1))),
            (2, Rc::new(|| false), Rc::new(|| {})),
            (3, Rc::new(|| true), Rc::new(|| {})),
        ];
        let live = prune_config_subscribers(&mut subscribers);
        assert_eq!(subscribers.iter().map(|(id, _, _)| *id).collect::<Vec<_>>(), [1, 3]);
        assert_eq!(live.len(), 2);
        for callback in &live {
            callback();
        }
        assert_eq!(calls.get(), 1);
    }

    #[test]
    fn a_reply_line_past_the_bound_is_refused_and_a_closed_socket_is_an_error() {
        use std::io::Cursor;

        let mut reader = Cursor::new(b"{\"error\":\"success\"}\n".to_vec());
        assert_eq!(read_reply_line(&mut reader).unwrap(), "{\"error\":\"success\"}\n");
        // Nothing more on the socket: the player has gone.
        assert_eq!(read_reply_line(&mut reader), Err("mpv closed the socket".to_owned()));

        // A line with no end inside the bound is refused rather than read without limit.
        let mut reader = Cursor::new(vec![b'x'; MAX_REPLY_BYTES as usize + 1]);
        assert_eq!(read_reply_line(&mut reader), Err("mpv's reply is too large".to_owned()));
    }

    #[test]
    fn upright_filter_undoes_the_rotation() {
        assert_eq!(upright_filter(0), None);
        assert_eq!(upright_filter(360), None);
        assert_eq!(upright_filter(90).as_deref(), Some("@rsimgv-upright:lavfi=[transpose=clock]"));
        assert_eq!(upright_filter(180).as_deref(), Some("@rsimgv-upright:lavfi=[hflip,vflip]"));
        assert_eq!(upright_filter(270).as_deref(), Some("@rsimgv-upright:lavfi=[transpose=cclock]"));
        assert_eq!(upright_filter(-90), upright_filter(270));
        assert!(upright_filter(45).is_some_and(|filter| filter.contains("rotate=0.785398")));
    }
}
