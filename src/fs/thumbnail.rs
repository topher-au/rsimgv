//! Thumbnails of pictures and videos, kept in the app's own cache (`~/.cache/rsimgv`). A thumbnail is made
//! on a worker thread at the smallest size that covers the item, and written as a JPEG at `JPEG_QUALITY`, with
//! transparency flattened onto white, as JPEG has none. The modification time, frame and crop it was made from
//! are in a comment segment a decoder passes over. A picture whose thumbnail is current for its modification
//! time is not decoded again. With the cache turned off, nothing is read from it or written to it, and
//! thumbnails last only as long as they are in memory. Thumbnails cached as PNGs by an older rsimgv are not
//! read: each is remade as a JPEG when next wanted, and its PNG is taken away then.
//!
//! A video's still thumbnail is a frame a tenth of the way in. Hovering a video asks for a sequence of up
//! to `MAX_FRAMES` frames spread through it, cached beside the thumbnails. Frames come from the `ffmpeg`
//! and `ffprobe` programs; without them, videos keep their icon.
//!
//! Like Nautilus's thumbnailer, only a few are made at a time, and a request that no item on screen
//! wants any more is dropped before it runs, or stopped if it already runs. How far from the screen items are still
//! wanted is set by the `Aggression` level: from only the items on screen, to the whole folder. Items off screen are asked
//! for with `prefetch_still` and wait for everything on screen, which can stop one of them to start at once. A thumbnail no item on screen shows any more can be let go from
//! memory too, and is read back when it is next wanted. They are made on a thread pool of their own, so however many
//! run, they leave GIO's few worker threads to folder listings.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::Read;
use std::process::Stdio;
use std::time::{Duration, Instant};
use std::fs::DirBuilder;
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};

use gtk::glib::object::Cast;
use gtk::prelude::PaintableExt;
use gtk::{gdk, gdk_pixbuf, gio, glib};

use crate::hash::string_hash;
use crate::mpv::framing::CropRect;
use super::FileStore;
use crate::vfs::{blocking, Location};
use crate::storage::thumbnail_frames::ThumbnailFrames;
use crate::storage::video_crops::VideoCrops;

/// Thumbnails made at the same time, unless the settings say otherwise.
const DEFAULT_THREADS: usize = 4;
/// Bytes of thumbnails kept in memory; the oldest go first. A 2048-pixel thumbnail alone is 16 MB.
const MAX_BYTES: usize = 256 * 1024 * 1024;
/// The sizes thumbnails are made at, in pixels. An item is shown from the smallest one that covers it.
pub const SIZES: [i32; 7] = [32, 64, 128, 256, 512, 1024, 2048];
/// The quality a stored JPEG thumbnail is written at, from 1 to 100, as the IPC's JPEG encoding defaults to.
const JPEG_QUALITY: &str = "85";
/// Most frames in a video's hover sequence.
pub const MAX_FRAMES: usize = 10;
/// Frame jobs made at the same time, so that they leave room for stills.
const MAX_FRAME_JOBS: usize = 1;
/// How long `ffmpeg` or `ffprobe` may run on one file before it is stopped.
const TOOL_TIMEOUT: Duration = Duration::from_secs(30);
/// How long one job may run before its slot is freed for others. The tools above stop at `TOOL_TIMEOUT`;
/// this bounds the rest (copying a file to the cache, decoding it), so a few jobs stalled on a hung
/// filesystem cannot hold every slot for the life of the process. A job that outlives the deadline ends
/// whenever it ends, and frees nothing more then.
const JOB_DEADLINE: Duration = Duration::from_secs(120);
/// The most output a tool may write before it is stopped as runaway. A frame PNG is a few megabytes at most;
/// `ffprobe`'s JSON is kilobytes.
const MAX_OUTPUT_BYTES: usize = 16 * 1024 * 1024;
/// How long to wait for a tool's output reader to finish after the tool has been killed or has exited, before
/// giving up on it and leaving its thread to end when the pipe closes.
const READER_JOIN_TIMEOUT: Duration = Duration::from_secs(2);

/// A thumbnail size, in pixels, one of `SIZES`.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct Size(i32);

impl Default for Size {
    /// The largest size, so that nothing is capped.
    fn default() -> Self {
        Self(SIZES[SIZES.len() - 1])
    }
}

impl Size {
    /// The smallest size that covers `pixels`: the next size up, which is then scaled down for the item.
    pub fn for_pixels(pixels: i32) -> Self {
        Self(SIZES.iter().copied().find(|&size| size >= pixels).unwrap_or(SIZES[SIZES.len() - 1]))
    }

    /// The largest size that is at most `pixels`, or the smallest one if `pixels` is below all of them.
    pub fn at_most(pixels: i32) -> Self {
        Self(SIZES.iter().copied().rev().find(|&size| size <= pixels).unwrap_or(SIZES[0]))
    }

    pub fn pixels(self) -> i32 {
        self.0
    }

    fn dir_name(self) -> String {
        self.0.to_string()
    }
}

/// How eagerly thumbnails are made for items that are not on screen.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Default)]
pub enum Aggression {
    /// Only the items on screen. A job whose item scrolls out of view is dropped, and stopped if it is running.
    Low,
    /// Also the items up to a page away from those on screen.
    #[default]
    Standard,
    /// Items up to two pages away, and making thumbnails goes on while a video plays.
    Increased,
    /// Items up to four pages away.
    High,
    /// Every item in the folder shown. What comes into view is made first, ahead of the rest.
    Extreme,
}

impl Aggression {
    pub const ALL: [Aggression; 5] = [Aggression::Low, Aggression::Standard, Aggression::Increased, Aggression::High, Aggression::Extreme];

    pub fn name(self) -> &'static str {
        match self {
            Aggression::Low => "low",
            Aggression::Standard => "standard",
            Aggression::Increased => "increased",
            Aggression::High => "high",
            Aggression::Extreme => "extreme",
        }
    }

    /// The level a setting value names, or the standard one for any other.
    pub fn from_name(name: &str) -> Self {
        Self::ALL.into_iter().find(|level| level.name() == name).unwrap_or_default()
    }

    /// How many pages away from the items on screen thumbnails are made for, or `None` for the whole folder.
    pub fn pages(self) -> Option<f64> {
        match self {
            Aggression::Low => Some(0.0),
            Aggression::Standard => Some(1.0),
            Aggression::Increased => Some(2.0),
            Aggression::High => Some(4.0),
            Aggression::Extreme => None,
        }
    }

    /// Whether making thumbnails goes on while a video plays, which can slow the video.
    pub fn works_during_playback(self) -> bool {
        self >= Aggression::Increased
    }
}

/// What a thumbnail is of.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Media {
    Picture,
    Video,
}

/// What a job makes: one still thumbnail, or the frames of a video's hover sequence.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Job {
    Still(Media),
    Frames,
}

/// One thing to make: the file, its modification time in seconds, the size class, and what to make.
#[derive(Clone, PartialEq, Eq, Hash)]
struct Key {
    location: Location,
    mtime: i64,
    size: Size,
    job: Job,
    /// The frame a video's still is made from, when one was chosen for it.
    frame: Option<i64>,
    /// The crop a video's still is made from, when one is locked and thumbnails follow it.
    crop: Option<CropRect>,
    /// Whether the still is wanted from a picture another system holds for the file, such as a Stash
    /// scene's cover image: set for a video with no frame chosen for it, whose still is made from that
    /// picture where there is one, and from the video itself where there is none.
    remote_cover: bool,
}

/// Receives the textures of a finished job.
type OnReady = dyn FnOnce(&[gdk::Texture]);

/// Says whether a request for a thumbnail, or the item it was given to, is still on screen.
type Wanted = Rc<dyn Fn() -> bool>;

/// A request for a thumbnail. `wanted` says whether it is still needed.
struct Waiter {
    wanted: Wanted,
    /// Whether it is for something on screen, which is made ahead of what is only being made ready.
    urgent: bool,
    /// For what is only being made ready: how far the item is from the screen now, the nearest being made first.
    rank: Option<Rc<dyn Fn() -> f64>>,
    on_ready: Box<OnReady>,
}

/// What has been made, by job.
type TextureCache = HashMap<Key, Vec<gdk::Texture>>;

#[derive(Default)]
struct Inner {
    root: PathBuf,
    /// What has been made in this process, by file.
    textures: RefCell<TextureCache>,
    /// The order the cached things were used in, with the stamp each had then, for evicting the least recently used.
    /// An entry whose stamp is no longer the thing's own is stale and is skipped.
    used: RefCell<VecDeque<(Key, u64)>>,
    /// The stamp of the latest use of each cached thing.
    stamps: RefCell<HashMap<Key, u64>>,
    /// The last stamp handed out.
    stamp: Cell<u64>,
    /// The bytes the textures in `textures` take up.
    bytes: Cell<usize>,
    /// Requests waiting for each thing, whether it is queued or being made.
    waiters: RefCell<HashMap<Key, Vec<Waiter>>>,
    /// Jobs waiting to be made, newest last, each with its stamp. `queued` holds the stamp that is current for each,
    /// so asking for a queued job again moves it to the newest end without searching the queue.
    queue: RefCell<VecDeque<(Key, u64)>>,
    /// The same for jobs that are only being made ready for items that are not on screen, which wait for all the others.
    queue_low: RefCell<Vec<(Key, u64)>>,
    queued: RefCell<HashMap<Key, u64>>,
    /// The slots of the jobs running now, each by the generation that took it: freeing by generation means a
    /// job that ends twice, outlives its deadline, or is abandoned with its future cannot free another job's
    /// slot or hold its own past the deadline.
    slots: RefCell<JobSlots>,
    /// The running jobs, each with the flag that stops it.
    cancels: RefCell<HashMap<Key, Arc<AtomicBool>>>,
    /// The largest size pictures' and videos' thumbnails are made at. A request for a larger size is made at this one.
    max_image: Cell<Size>,
    max_video: Cell<Size>,
    /// How eagerly thumbnails are made for items off screen, and the streams reported playing (by object
    /// identity): a video is playing, for pausing purposes, while any window's stream is in the set, so one
    /// window stopping cannot clear another's playing state.
    aggression: Cell<Aggression>,
    playing_streams: RefCell<HashSet<usize>>,
    /// Whether the timer that stops jobs nothing wants is running, and the timers themselves.
    watching: Cell<bool>,
    timers: Timers,
    /// What to call when the level is set: a subscription id, whether the watched-for object is still alive,
    /// and the callback. No strong reference to the watched-for object is kept, so a watcher whose object is
    /// gone is pruned at the next change of level (and on the next registration).
    aggression_watchers: RefCell<Vec<(u64, Rc<dyn Fn() -> bool>, Rc<dyn Fn()>)>>,
    /// The next aggression watcher subscription id to hand out.
    aggression_watch_next: Cell<u64>,
    /// How many jobs may run at the same time.
    max_jobs: Cell<usize>,
    /// The threads that make the jobs.
    pool: Option<glib::ThreadPool>,
    /// Whether the cache under `root` is used.
    disk_cache: Cell<bool>,
    /// Whether video stills follow the crop locked for the video.
    crop_video: Cell<bool>,
    /// Whether things that no item shows any more are let go from `textures`.
    unload_offscreen: Cell<bool>,
    /// What each thing was given to, for as long as that is still on screen.
    holders: RefCell<HashMap<Key, Vec<Wanted>>>,
    /// Whether a pass over `holders` is waiting to run.
    unload_pending: Cell<bool>,
    /// The things that could not be made, so they are not tried again.
    failed: RefCell<FailedSet>,
}

/// The slots of the jobs running now, each stamped with the generation that took it and when, and which of
/// them are frame jobs. `frames` holds only generations still in `starts`.
#[derive(Default)]
struct JobSlots {
    starts: HashMap<u64, Instant>,
    frames: HashSet<u64>,
    next: u64,
}

impl JobSlots {
    /// Takes a slot for a frame job where `frames` is set, giving back the generation that owns it.
    fn acquire(&mut self, frames: bool, now: Instant) -> u64 {
        self.next += 1;
        self.starts.insert(self.next, now);
        if frames {
            self.frames.insert(self.next);
        }
        self.next
    }

    /// Frees the slot `generation` owns, frame marking included. Whether it was still held.
    fn release(&mut self, generation: u64) -> bool {
        self.frames.remove(&generation);
        self.starts.remove(&generation).is_some()
    }

    /// Frees every slot held at least `deadline` ago. How many were freed.
    fn reap(&mut self, now: Instant, deadline: Duration) -> usize {
        let before = self.starts.len();
        self.starts.retain(|_, started| now.duration_since(*started) < deadline);
        let freed = before - self.starts.len();
        if freed > 0 {
            self.frames.retain(|generation| self.starts.contains_key(generation));
        }
        freed
    }

    fn len(&self) -> usize {
        self.starts.len()
    }

    fn frames_len(&self) -> usize {
        self.frames.len()
    }
}

/// Frees its job's slot on drop — including a future abandoned or unwinding from a panic — so no slot is
/// left counting a job that is not there any more. Freeing a slot `finish` or the deadline already freed is
/// a no-op in the generations map, never a second freeing. The next job is started by the usual paths
/// (a request, a finish, the watching timer), not from the drop, which may itself run while shutting down.
struct JobSlotGuard {
    thumbnails: Thumbnails,
    generation: u64,
}

impl Drop for JobSlotGuard {
    fn drop(&mut self) {
        if let Ok(mut slots) = self.thumbnails.inner.slots.try_borrow_mut() {
            slots.release(self.generation);
        }
    }
}

/// The things that could not be made, oldest first, remembered up to a bound so a folder of broken files cannot
/// grow this without limit for the life of the process. Inserting past the bound forgets the oldest, which is then
/// tried again if it is asked for — the same bounding `hold` applies to one thumbnail's holders.
#[derive(Default)]
struct FailedSet {
    keys: HashSet<Key>,
    /// The keys in insertion order, oldest first; may hold stale entries for keys already forgotten.
    oldest: VecDeque<Key>,
}

/// How many failures are remembered.
const MAX_FAILED: usize = 4096;

impl FailedSet {
    fn insert(&mut self, key: Key) {
        if self.keys.insert(key.clone()) {
            self.oldest.push_back(key);
            while self.keys.len() > MAX_FAILED {
                let Some(oldest) = self.oldest.pop_front() else { break };
                self.keys.remove(&oldest);
            }
        }
    }

    fn contains(&self, key: &Key) -> bool {
        self.keys.contains(key)
    }

    fn remove(&mut self, key: &Key) {
        if self.keys.remove(key) {
            self.oldest.retain(|oldest| oldest != key);
        }
    }

    fn retain(&mut self, keep: impl Fn(&Key) -> bool) {
        self.keys.retain(&keep);
        self.oldest.retain(|key| keep(key));
    }

    /// The remembered failures matching `matching`, oldest first.
    fn matching(&self, matching: impl Fn(&Key) -> bool) -> Vec<Key> {
        self.oldest.iter().filter(|key| matching(*key) && self.keys.contains(*key)).cloned().collect()
    }
}

/// The timers that follow the running jobs and let go of thumbnails nothing shows. They are owned here so that
/// dropping the thumbnails removes them: `timeout_add_local` puts them on the process's main context, where a timer
/// holds a callback that may not be run from another thread.
#[derive(Default)]
struct Timers {
    watch: RefCell<Option<glib::SourceId>>,
    unload: RefCell<Option<glib::SourceId>>,
}

impl Drop for Timers {
    fn drop(&mut self) {
        for source in [self.watch.get_mut().take(), self.unload.get_mut().take()].into_iter().flatten() {
            source.remove();
        }
    }
}

/// How long after an item leaves the screen its thumbnail is let go, so a quick scroll back finds it still there.
const UNLOAD_DELAY: Duration = Duration::from_secs(1);

/// The most holders remembered for one thumbnail.
const MAX_HOLDERS: usize = 8;

/// How many days a thumbnail may go unmade before the start-up sweep removes it. It is made again when it is needed.
const KEEP_DAYS: u64 = 90;

/// How long a temporary thumbnail write may be left behind before the start-up sweep removes it. A write takes
/// moments, so an hour-old temporary is a crash's, never a concurrent instance's fresh write.
const TEMP_GRACE: Duration = Duration::from_secs(60 * 60);

/// How many days an orphaned temporary file beside the settings, playlist and folder-sort files may be left before
/// the start-up sweep removes it. Longer than a thumbnail's grace, since those are written rarely, and a writer
/// may be another instance still running.
const CONFIG_TEMP_DAYS: u64 = 7;

thread_local! {
    static SHARED: Thumbnails = start_shared();
}

/// The app's thumbnails in the user's cache, with the sweep of stale ones started in the background.
fn start_shared() -> Thumbnails {
    let root = glib::user_cache_dir().join("rsimgv");
    sweep(root.clone());
    // The settings file's folder also holds the playlist and folder-sort files, whose atomic writes can be
    // orphaned by a crash the same way; sweep those orphans too, on their longer leash.
    if let Some(dir) = crate::settings::config_path().parent().map(Path::to_path_buf).filter(|dir| !dir.as_os_str().is_empty()) {
        sweep_config_orphans(dir);
    }
    Thumbnails::with_root(root)
}

/// Removes, in the background, the thumbnails under `root` that have not been made for `KEEP_DAYS`, and the temporary
/// files that writes left behind long enough ago (`TEMP_GRACE`) that they cannot be a concurrent instance's work.
fn sweep(root: PathBuf) {
    std::thread::spawn(move || sweep_once(&root, std::time::SystemTime::now()));
}

fn sweep_once(root: &Path, now: std::time::SystemTime) {
    let (Some(oldest), Some(temp_oldest)) = (
        now.checked_sub(Duration::from_secs(KEEP_DAYS * 24 * 60 * 60)),
        now.checked_sub(TEMP_GRACE),
    ) else {
        return;
    };
    let mut folders = vec![root.to_path_buf()];
    while let Some(folder) = folders.pop() {
        let Ok(read) = std::fs::read_dir(&folder) else { continue };
        for entry in read.flatten() {
            let path = entry.path();
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                folders.push(path);
                continue;
            }
            let temporary = path.extension().is_some_and(|extension| extension == "tmp");
            let limit = if temporary { temp_oldest } else { oldest };
            if entry.metadata().and_then(|metadata| metadata.modified()).is_ok_and(|modified| modified < limit) {
                let _ = std::fs::remove_file(&path);
            }
        }
    }
}

/// Removes, in the background, the orphaned temporary files in the config folder `dir` (beside the settings,
/// playlist and folder-sort files) older than `CONFIG_TEMP_DAYS`. Only names an atomic write of ours could have
/// left are touched; anything else in that folder is the user's or another program's.
fn sweep_config_orphans(dir: PathBuf) {
    std::thread::spawn(move || sweep_config_orphans_once(&dir, std::time::SystemTime::now()));
}

fn sweep_config_orphans_once(dir: &Path, now: std::time::SystemTime) {
    let Some(oldest) = now.checked_sub(Duration::from_secs(CONFIG_TEMP_DAYS * 24 * 60 * 60)) else {
        return;
    };
    let Ok(read) = std::fs::read_dir(dir) else { return };
    for entry in read.flatten() {
        if !is_atomic_orphan(&entry.file_name()) {
            continue;
        }
        if entry.metadata().and_then(|metadata| metadata.modified()).is_ok_and(|modified| modified < oldest) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Whether `name` is the temporary file an atomic write leaves when it dies between creating it and renaming it:
/// `<name>.<pid>.<counter>.tmp`, the pattern `storage::atomic_file` documents.
fn is_atomic_orphan(name: &std::ffi::OsStr) -> bool {
    let Some(name) = name.to_str() else { return false };
    let Some(stem) = name.strip_suffix(".tmp") else { return false };
    let numeric = |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
    let mut parts = stem.rsplit('.');
    // Counter, then pid, then at least some of the file's own name before them.
    matches!((parts.next(), parts.next(), parts.next()), (Some(counter), Some(pid), Some(name)) if numeric(counter) && numeric(pid) && !name.is_empty())
}

/// The thumbnails of the app: one per process, like the file store.
#[derive(Clone)]
pub struct Thumbnails {
    inner: Rc<Inner>,
}

/// Registers `stream` in `playing` when it starts playing and unregisters it when it stops. Registering twice and
/// unregistering a stream that is not registered are both harmless, as a stream reports its playing state again
/// when it is released.
fn apply_media_playing(playing: &mut HashSet<usize>, stream: usize, is_playing: bool) {
    if is_playing {
        playing.insert(stream);
    } else {
        playing.remove(&stream);
    }
}

impl Thumbnails {
    /// The thumbnails of this app, in the user's thumbnail cache.
    pub fn shared() -> Self {
        SHARED.with(Self::clone)
    }

    fn with_root(root: PathBuf) -> Self {
        Self {
            inner: Rc::new(Inner {
                root,
                max_jobs: Cell::new(DEFAULT_THREADS.min(thread_limit())),
                disk_cache: Cell::new(true),
                unload_offscreen: Cell::new(true),
                pool: Some(glib::ThreadPool::shared(None).expect("a shared thread pool does not start any threads yet")),
                ..Inner::default()
            }),
        }
    }

    /// Makes up to `threads` thumbnails at the same time, at most the number of threads on the system. Jobs already
    /// running over a lower count finish; a higher count starts the queued ones now.
    pub fn set_thread_count(&self, threads: usize) {
        self.inner.max_jobs.set(threads.clamp(1, thread_limit()));
        self.start_jobs();
    }

    /// Sets the largest size thumbnails of `media` are made at. An item still asks for the size its own size needs, but
    /// the thumbnail is made no larger than `max`, and is scaled up or down by the item as it is shown.
    pub fn set_max_size(&self, media: Media, max: Size) {
        match media {
            Media::Picture => self.inner.max_image.set(max),
            Media::Video => self.inner.max_video.set(max),
        }
    }

    /// `size`, capped at the largest size set for thumbnails of `media`.
    fn capped(&self, size: Size, media: Media) -> Size {
        let max = match media {
            Media::Picture => self.inner.max_image.get(),
            Media::Video => self.inner.max_video.get(),
        };
        size.min(max)
    }

    /// Sets how eagerly thumbnails are made for items that are not on screen. Jobs nothing wants any more are stopped, and
    /// the others go on.
    pub fn set_aggression(&self, level: Aggression) {
        let changed = self.inner.aggression.replace(level) != level;
        self.stop_unwanted();
        self.start_jobs();
        if changed {
            // Whether a watcher is still alive is asked, and the watchers are called, with no borrow held, so one
            // that sets the level again (re-entering here) cannot panic on the borrow.
            let snapshot: Vec<(u64, Rc<dyn Fn() -> bool>, Rc<dyn Fn()>)> = self.inner.aggression_watchers.borrow().clone();
            let mut dead = Vec::new();
            let mut callbacks = Vec::new();
            for (id, alive, callback) in &snapshot {
                if alive() {
                    callbacks.push(callback.clone());
                } else {
                    dead.push(*id);
                }
            }
            if !dead.is_empty() {
                self.inner.aggression_watchers.borrow_mut().retain(|(id, _, _)| !dead.contains(id));
            }
            for watcher in callbacks {
                watcher();
            }
        }
    }

    /// Calls `callback` whenever the level is set, for as long as `guard`'s object is alive, so what asks for
    /// thumbnails ahead of time can ask again. Dead watchers are pruned at the next change of level; the
    /// returned id also ends the watch at once with `unwatch_aggression`, for whoever owns the registration
    /// and has a teardown hook.
    pub fn watch_aggression<T: glib::object::ObjectType>(&self, guard: glib::WeakRef<T>, callback: impl Fn() + 'static) -> u64 {
        let alive: Rc<dyn Fn() -> bool> = Rc::new(move || guard.upgrade().is_some());
        let id = self.inner.aggression_watch_next.get();
        self.inner.aggression_watch_next.set(id + 1);
        // Dead watchers are pruned first, asking whether each is alive with no borrow held.
        let snapshot: Vec<(u64, Rc<dyn Fn() -> bool>)> =
            self.inner.aggression_watchers.borrow().iter().map(|(id, alive, _)| (*id, alive.clone())).collect();
        let dead: Vec<u64> = snapshot.into_iter().filter(|(_, alive)| !alive()).map(|(id, _)| id).collect();
        let mut watchers = self.inner.aggression_watchers.borrow_mut();
        if !dead.is_empty() {
            watchers.retain(|(watcher, _, _)| !dead.contains(watcher));
        }
        watchers.push((id, alive, Rc::new(callback)));
        id
    }

    /// Ends the aggression watch `id`: it is not called again, and its entry leaves the list at once.
    pub fn unwatch_aggression(&self, id: u64) {
        self.inner.aggression_watchers.borrow_mut().retain(|(watcher, _, _)| *watcher != id);
    }

    pub fn aggression(&self) -> Aggression {
        self.inner.aggression.get()
    }

    /// Notes whether the stream `stream` is playing, registering or unregistering it by identity. The thumbnails
    /// are shared by every window, so the playing state is a set rather than a flag: media counts as playing
    /// while any registered stream is playing, and one window's stream stopping leaves another's untouched. Below
    /// `Increased`, nothing is made then, and what is running is stopped and put back in the queue.
    pub fn set_media_playing<T: glib::object::ObjectType>(&self, stream: &T, playing: bool) {
        let id = <T as glib::object::ObjectType>::as_ptr(stream) as usize;
        apply_media_playing(&mut self.inner.playing_streams.borrow_mut(), id, playing);
        self.stop_unwanted();
        self.start_jobs();
    }

    /// Whether making thumbnails waits, because a video is playing.
    fn paused(&self) -> bool {
        !self.inner.playing_streams.borrow().is_empty() && !self.inner.aggression.get().works_during_playback()
    }

    /// Stops the running jobs that nothing wants any more, or all of them while making thumbnails is paused. A stopped job
    /// that something still wants goes back in the queue.
    fn stop_unwanted(&self) {
        let paused = self.paused();
        // Whether anything still wants each running job is asked with no borrow held, so a `wanted` that asks
        // for a thumbnail again (re-entering `request`) cannot panic on a borrow already out.
        let running: Vec<(Arc<AtomicBool>, Vec<Wanted>)> = {
            let cancels = self.inner.cancels.borrow();
            let waiters = self.inner.waiters.borrow();
            cancels
                .iter()
                .map(|(key, flag)| {
                    let wanteds = waiters.get(key).map_or_else(Vec::new, |list| list.iter().map(|waiter| waiter.wanted.clone()).collect());
                    (flag.clone(), wanteds)
                })
                .collect()
        };
        for (flag, wanteds) in running {
            if paused || !wanteds.iter().any(|wanted| wanted()) {
                flag.store(true, Ordering::Relaxed);
            }
        }
    }

    /// Looks every moment for running jobs that nothing wants any more, while any run, and stops them.
    fn watch_running(&self) {
        if self.inner.watching.replace(true) {
            return;
        }
        // The timer holds only a weak reference, so it does not keep the thumbnails alive. Dropping them removes it.
        let inner = Rc::downgrade(&self.inner);
        let source = glib::timeout_add_local(Duration::from_millis(100), move || {
            let Some(inner) = inner.upgrade() else { return glib::ControlFlow::Break };
            let thumbnails = Thumbnails { inner };
            // Slots whose jobs have stalled past the deadline are freed here too, not only when something
            // is next asked for, and the queued jobs take them at once.
            if thumbnails.reap_slots() > 0 {
                thumbnails.start_jobs();
            }
            if thumbnails.live_running() == 0 {
                let inner = &thumbnails.inner;
                inner.watching.set(false);
                *inner.timers.watch.borrow_mut() = None;
                return glib::ControlFlow::Break;
            }
            thumbnails.stop_unwanted();
            glib::ControlFlow::Continue
        });
        *self.inner.timers.watch.borrow_mut() = Some(source);
    }

    /// Sets whether thumbnails are read from and written to the disk. What is already there is left alone: it is
    /// current again if the cache is turned back on, and the start-up sweep removes it in time.
    pub fn set_disk_cache(&self, on: bool) {
        self.inner.disk_cache.set(on);
    }

    /// Sets whether video stills follow the crop locked for the video.
    pub fn set_crop_video(&self, on: bool) {
        self.inner.crop_video.set(on);
    }

    /// Sets whether thumbnails that no item shows any more are let go from memory. Otherwise they stay until the memory
    /// budget pushes them out.
    pub fn set_unload_offscreen(&self, on: bool) {
        self.inner.unload_offscreen.set(on);
        if on {
            self.unload_soon();
        }
    }

    /// Whether thumbnails that no item shows any more are let go from memory, so items leaving the screen should let
    /// go of theirs too.
    pub fn unloads_offscreen(&self) -> bool {
        self.inner.unload_offscreen.get()
    }

    /// Looks, in a moment, for thumbnails that no item shows any more. Called when an item leaves the screen.
    pub fn unload_soon(&self) {
        if self.inner.unload_pending.replace(true) {
            return;
        }
        let inner = Rc::downgrade(&self.inner);
        let source = glib::timeout_add_local_once(UNLOAD_DELAY, move || {
            let Some(inner) = inner.upgrade() else { return };
            *inner.timers.unload.borrow_mut() = None;
            let thumbnails = Thumbnails { inner };
            thumbnails.inner.unload_pending.set(false);
            thumbnails.unload_offscreen();
        });
        *self.inner.timers.unload.borrow_mut() = Some(source);
    }

    /// Forgets what is no longer on screen, and lets go of the thumbnails that leaves with nothing to show them.
    fn unload_offscreen(&self) {
        // Whether each holder still shows its thumbnail is asked with no borrow held, so a `wanted` that asks
        // for a thumbnail again cannot panic on the borrow; the holders are then pruned to the ones still wanted.
        let snapshot: Vec<(Key, Vec<Wanted>)> = self.inner.holders.borrow().iter().map(|(key, list)| (key.clone(), list.clone())).collect();
        let still_wanted: Vec<(Key, Vec<Wanted>)> =
            snapshot.into_iter().map(|(key, list)| (key, list.into_iter().filter(|wanted| wanted()).collect())).collect();
        {
            let mut holders = self.inner.holders.borrow_mut();
            for (key, kept) in &still_wanted {
                if let Some(list) = holders.get_mut(key) {
                    list.retain(|wanted| kept.iter().any(|kept| Rc::ptr_eq(kept, wanted)));
                }
            }
            // A key from the snapshot whose holders have all gone leaves the map; one that arrived while
            // `wanted` was being asked is not this pass's to judge.
            holders.retain(|key, list| !list.is_empty() || still_wanted.iter().all(|(kept, _)| kept != key));
        }
        if !self.inner.unload_offscreen.get() {
            return;
        }
        let gone: Vec<Key> = {
            let holders = self.inner.holders.borrow();
            self.inner.textures.borrow().keys().filter(|key| !holders.contains_key(*key)).cloned().collect()
        };
        for key in gone {
            self.forget(&key);
        }
    }

    /// Lets go of every still thumbnail kept in memory, and stops the making of the ones still under way, so
    /// what is asked for next is made again. What is on screen keeps the texture it already shows.
    pub fn clear_memory_stills(&self) {
        self.clear_memory(false);
    }

    /// Lets go of every sequence of frames kept in memory, and stops the making of the ones still under way.
    pub fn clear_memory_frames(&self) {
        self.clear_memory(true);
    }

    /// Lets go of the in-memory thumbnails of one kind of job, `Job::Frames` when `frames`, and stills
    /// otherwise: what is queued or being made for them is dropped, so a job finishing now finds nothing
    /// waiting for it and is not queued again.
    fn clear_memory(&self, frames: bool) {
        let matching = |job: &Job| matches!(job, Job::Frames) == frames;
        for (key, flag) in self.inner.cancels.borrow().iter() {
            if matching(&key.job) {
                flag.store(true, Ordering::Relaxed);
            }
        }
        self.inner.waiters.borrow_mut().retain(|key, _| !matching(&key.job));
        self.inner.queued.borrow_mut().retain(|key, _| !matching(&key.job));
        self.inner.queue.borrow_mut().retain(|(key, _)| !matching(&key.job));
        self.inner.queue_low.borrow_mut().retain(|(key, _)| !matching(&key.job));
        self.inner.failed.borrow_mut().retain(|key| !matching(&key.job));
        self.inner.holders.borrow_mut().retain(|key, _| !matching(&key.job));
        self.inner.stamps.borrow_mut().retain(|key, _| !matching(&key.job));
        self.inner.used.borrow_mut().retain(|(key, _)| !matching(&key.job));
        let mut textures = self.inner.textures.borrow_mut();
        let keys: Vec<Key> = textures.keys().filter(|key| matching(&key.job)).cloned().collect();
        let mut bytes = self.inner.bytes.get();
        for key in &keys {
            if let Some(done) = textures.remove(key) {
                bytes = bytes.saturating_sub(bytes_of(&done));
            }
        }
        drop(textures);
        self.inner.bytes.set(bytes);
    }

    /// Lets go of the cached thing `key`.
    fn forget(&self, key: &Key) {
        self.inner.stamps.borrow_mut().remove(key);
        if let Some(removed) = self.inner.textures.borrow_mut().remove(key) {
            self.inner.bytes.set(self.inner.bytes.get() - bytes_of(&removed));
        }
    }

    /// Remembers that `key` was given to something, which holds on to it while `wanted` says so. A folder that keeps
    /// cycling asks for the same pictures again and again, so only the latest few holders are kept. Losing one costs
    /// at most reading the thumbnail back.
    fn hold(&self, key: &Key, wanted: Wanted) {
        // Whether the holders so far still show it is asked with no borrow held, so a `wanted` that asks for a
        // thumbnail again cannot panic on the borrow; only the ones still wanted are kept.
        let existing: Vec<Wanted> = self.inner.holders.borrow().get(key).cloned().unwrap_or_default();
        let kept: Vec<Wanted> = existing.into_iter().filter(|wanted| wanted()).collect();
        let mut holders = self.inner.holders.borrow_mut();
        let list = holders.entry(key.clone()).or_default();
        list.retain(|wanted| kept.iter().any(|kept| Rc::ptr_eq(kept, wanted)));
        if list.len() >= MAX_HOLDERS {
            list.remove(0);
        }
        list.push(wanted);
    }

    /// Whether a thumbnail of the file at `path` is in memory.
    #[cfg(test)]
    pub fn has_loaded(&self, location: &Location) -> bool {
        self.inner.textures.borrow().keys().any(|key| key.location == *location)
    }

    /// The largest still thumbnail of the file at `path`, modified at `mtime`, that has already been made: in memory, or in the
    /// cache on the disk. Nothing is made for it, so there is none for a file that has not been thumbnailed.
    pub async fn best_existing(&self, location: &Location, mtime: i64) -> Option<gdk::Texture> {
        let frame = chosen_frame(location);
        let crop = chosen_crop(location, self.inner.crop_video.get());
        let in_memory = {
            let textures = self.inner.textures.borrow();
            textures
                .iter()
                .filter(|(key, _)| {
                    key.location == *location && key.mtime == mtime && key.frame == frame && key.crop == crop && matches!(key.job, Job::Still(_))
                })
                .max_by_key(|(key, _)| key.size.pixels())
                .and_then(|(key, textures)| textures.first().map(|texture| (key.size.pixels(), texture.clone())))
        };
        let above = in_memory.as_ref().map_or(0, |(size, _)| *size);
        if self.inner.disk_cache.get() {
            let (root, file) = (self.inner.root.clone(), location.clone());
            // Only a size larger than the one in memory is worth reading.
            let found = gio::spawn_blocking(move || largest_on_disk(&root, &file, mtime, above, frame, crop)).await.ok().flatten();
            if let Some(pixels) = found {
                return Some(pixels.texture());
            }
        }
        in_memory.map(|(_, texture)| texture)
    }

    /// Calls `on_ready` with the still thumbnail of the file at `path`, modified at `mtime`, once it is made.
    /// A thumbnail already made is given at once. Nothing is called if it cannot be made.
    pub fn request_still(
        &self,
        location: &Location,
        mtime: i64,
        media: Media,
        size: Size,
        wanted: impl Fn() -> bool + 'static,
        on_ready: impl FnOnce(&gdk::Texture) + 'static,
    ) {
        self.request_still_or_failed(location, mtime, media, size, wanted, move |texture| {
            if let Some(texture) = texture {
                on_ready(texture);
            }
        });
    }

    /// Like `request_still`, but `on_done` is also called with `None` when the thumbnail cannot be made, so the
    /// caller can count it as done.
    pub fn request_still_or_failed(
        &self,
        location: &Location,
        mtime: i64,
        media: Media,
        size: Size,
        wanted: impl Fn() -> bool + 'static,
        on_done: impl FnOnce(Option<&gdk::Texture>) + 'static,
    ) {
        let frame = (media == Media::Video).then(|| chosen_frame(location)).flatten();
        let crop = (media == Media::Video).then(|| chosen_crop(location, self.inner.crop_video.get())).flatten();
        // With no frame chosen locally, a picture another system holds for the file is wanted instead of
        // one made from the video itself, where it has one.
        let remote_cover = media == Media::Video && frame.is_none();
        let key = key_cover(location, mtime, self.capped(size, media), Job::Still(media), frame, crop, remote_cover);
        self.request(key, None, wanted, move |textures| on_done(textures.first()));
    }

    /// Makes the still thumbnail of the file at `path` ready, for an item that is not on screen. It waits for every
    /// request from something on screen, and is stopped and dropped once `wanted` says no.
    /// `rank` says how far the item is from the screen now: the nearest is made first.
    pub fn prefetch_still(
        &self,
        location: &Location,
        mtime: i64,
        media: Media,
        size: Size,
        rank: impl Fn() -> f64 + 'static,
        wanted: impl Fn() -> bool + 'static,
        on_ready: impl FnOnce(&gdk::Texture) + 'static,
    ) {
        let frame = (media == Media::Video).then(|| chosen_frame(location)).flatten();
        let crop = (media == Media::Video).then(|| chosen_crop(location, self.inner.crop_video.get())).flatten();
        let remote_cover = media == Media::Video && frame.is_none();
        let key = key_cover(location, mtime, self.capped(size, media), Job::Still(media), frame, crop, remote_cover);
        self.request(key, Some(Rc::new(rank)), wanted, move |textures| {
            if let Some(texture) = textures.first() {
                on_ready(texture);
            }
        });
    }

    /// Calls `on_ready` with the frames of the video at `path`, spread through it, once they are made.
    pub fn request_frames(
        &self,
        location: &Location,
        mtime: i64,
        size: Size,
        wanted: impl Fn() -> bool + 'static,
        on_ready: impl FnOnce(&[gdk::Texture]) + 'static,
    ) {
        self.request(key(location, mtime, self.capped(size, Media::Video), Job::Frames), None, wanted, on_ready);
    }

    /// Sets the frame `frame` as the video's thumbnail, removes the thumbnails already made for it, and makes one at
    /// `pixels` across. `on_ready` is called on the main loop once it is made. The frame is also sent, at a
    /// larger size, as the picture another system holds for the file where it has one to replace: a Stash
    /// scene's cover image.
    pub fn set_frame(&self, location: &Location, mtime: i64, frame: i64, pixels: i32, on_ready: impl FnOnce() + 'static) {
        match ThumbnailFrames::shared() {
            Some(frames) => {
                if let Err(err) = frames.set(location, Some(frame)) {
                    eprintln!("rsimgv: could not keep the thumbnail frame: {err}");
                    return;
                }
            }
            None => {
                eprintln!("rsimgv: could not keep the thumbnail frame: the database is unavailable");
                return;
            }
        }
        self.remove_stills(location);
        let size = Size::for_pixels(pixels);
        self.request_still(location, mtime, Media::Video, size, || true, move |_| on_ready());
        let cover_location = location.clone();
        self.request_still_or_failed(location, mtime, Media::Video, Size::for_pixels(1024), || true, move |texture| {
            if let Some(texture) = texture {
                push_remote_cover(&cover_location, texture);
            }
        });
    }

    /// Removes the still thumbnails of `path` from memory and the cache, in every size, so the next one is made again.
    fn remove_stills(&self, location: &Location) {
        let keys: Vec<Key> = self
            .inner
            .textures
            .borrow()
            .keys()
            .filter(|key| key.location == *location && matches!(key.job, Job::Still(_)))
            .cloned()
            .collect();
        for key in &keys {
            self.forget(key);
            self.inner.failed.borrow_mut().remove(key);
        }
        let failed: Vec<Key> = self.inner.failed.borrow().matching(|key| key.location == *location && matches!(key.job, Job::Still(_)));
        for key in failed {
            self.inner.failed.borrow_mut().remove(&key);
        }
        let still = |key: &Key| key.location == *location && matches!(key.job, Job::Still(_));
        self.inner.queued.borrow_mut().retain(|key, _| !still(key));
        self.inner.waiters.borrow_mut().retain(|key, _| !still(key));
        if self.inner.disk_cache.get() {
            if let Some(uri) = thumbnail_uri(location) {
                let digest = string_hash(uri.as_str());
                for size in SIZES {
                    let file = filed(&self.inner.root.join(size.to_string()), &format!("{digest}.jpg"));
                    let _ = std::fs::remove_file(&file);
                    remove_png_sibling(&file);
                }
            }
        }
    }

    fn request(&self, key: Key, rank: Option<Rc<dyn Fn() -> f64>>, wanted: impl Fn() -> bool + 'static, on_ready: impl FnOnce(&[gdk::Texture]) + 'static) {
        let wanted: Wanted = Rc::new(wanted);
        let cached = self.inner.textures.borrow().get(&key).cloned();
        if let Some(textures) = cached {
            self.touch(&key);
            self.hold(&key, wanted);
            on_ready(&textures);
            return;
        }
        if self.inner.failed.borrow().contains(&key) {
            on_ready(&[]);
            return;
        }
        let waiter = Waiter {
            wanted,
            urgent: rank.is_none(),
            rank,
            on_ready: Box::new(on_ready),
        };
        // Requests that no longer want it are dropped first, so the list does not grow each time a cell asks again.
        // Whether they still want it is asked with no borrow held, so a `wanted` that asks for a thumbnail again
        // cannot panic on the borrow.
        let existing = self
            .inner
            .waiters
            .borrow()
            .get(&key)
            .map(|list| list.iter().map(|waiter| waiter.wanted.clone()).collect::<Vec<_>>());
        if let Some(wanteds) = existing {
            let mut kept = wanteds.iter().map(|wanted| wanted()).collect::<Vec<_>>().into_iter();
            let urgent = {
                let mut waiters = self.inner.waiters.borrow_mut();
                match waiters.get_mut(&key) {
                    Some(list) => {
                        list.retain(|_| kept.next().unwrap_or(true));
                        list.push(waiter);
                        list.iter().any(|waiter| waiter.urgent)
                    }
                    // It finished while `wanted` was being asked, so this is a new request for the thing.
                    None => {
                        let urgent = waiter.urgent;
                        waiters.insert(key.clone(), vec![waiter]);
                        urgent
                    }
                }
            };
            // Asked for again while queued, so it is wanted now: it moves to the front of the queue.
            if self.inner.queued.borrow().contains_key(&key) {
                self.enqueue(key, urgent);
                self.make_room_for(urgent);
            }
            return;
        }
        let urgent = waiter.urgent;
        self.inner.waiters.borrow_mut().insert(key.clone(), vec![waiter]);
        self.enqueue(key, urgent);
        self.make_room_for(urgent);
        self.start_jobs();
    }

    /// When something on screen is waiting and every job slot is taken, stops a job that is only making something ready
    /// for an item off screen, so the one on screen starts at once. The stopped job goes back in the queue.
    fn make_room_for(&self, urgent: bool) {
        if !urgent || self.live_running() < self.inner.max_jobs.get() {
            return;
        }
        let victim = {
            let waiters = self.inner.waiters.borrow();
            let cancels = self.inner.cancels.borrow();
            cancels.iter().find(|(key, _)| waiters.get(*key).is_none_or(|list| list.iter().all(|waiter| !waiter.urgent))).map(|(_, flag)| flag.clone())
        };
        if let Some(flag) = victim {
            flag.store(true, Ordering::Relaxed);
        }
    }

    /// Puts `key` at the newest end of the queue for jobs for things on screen, or in the queue for the rest.
    fn enqueue(&self, key: Key, urgent: bool) {
        let stamp = self.next_stamp();
        self.inner.queued.borrow_mut().insert(key.clone(), stamp);
        let live = self.inner.queued.borrow().len();
        if urgent {
            let mut queue = self.inner.queue.borrow_mut();
            queue.push_back((key, stamp));
            // Moved jobs leave stale entries behind; they are cleared out once they outnumber the live ones.
            if queue.len() > 2 * live + 64 {
                let queued = self.inner.queued.borrow();
                queue.retain(|(key, stamp)| queued.get(key) == Some(stamp));
            }
        } else {
            let mut queue = self.inner.queue_low.borrow_mut();
            queue.push((key, stamp));
            if queue.len() > 2 * live + 64 {
                let queued = self.inner.queued.borrow();
                queue.retain(|(key, stamp)| queued.get(key) == Some(stamp));
            }
        }
    }

    /// How far from the screen the item of the queued job `key` is now: the nearest of those waiting for it.
    fn rank_of(&self, key: &Key) -> f64 {
        // Asked with no borrow held, so a `wanted` or `rank` that asks for a thumbnail again cannot panic on it.
        let snapshot: Vec<(Wanted, Option<Rc<dyn Fn() -> f64>>)> = self
            .inner
            .waiters
            .borrow()
            .get(key)
            .map(|list| list.iter().map(|waiter| (waiter.wanted.clone(), waiter.rank.clone())).collect())
            .unwrap_or_default();
        snapshot
            .iter()
            .filter(|(wanted, _)| wanted())
            .filter_map(|(_, rank)| rank.as_ref().map(|rank| rank()))
            .min_by(f64::total_cmp)
            .unwrap_or(f64::MAX)
    }

    fn next_stamp(&self) -> u64 {
        let stamp = self.inner.stamp.get() + 1;
        self.inner.stamp.set(stamp);
        stamp
    }

    /// The newest queued job for something on screen with its stamp, or else the one for the item nearest the screen, skipping
    /// stale entries.
    fn pop_newest(&self) -> Option<(Key, u64)> {
        loop {
            let Some((key, stamp)) = self.inner.queue.borrow_mut().pop_back() else { break };
            if self.inner.queued.borrow().get(&key) == Some(&stamp) {
                return Some((key, stamp));
            }
        }
        // How near each of the rest is asked with no borrow held (a `rank` is the caller's own code and may ask
        // for a thumbnail again), then the nearest is taken from the queue as it stands after that asking.
        loop {
            let entries: Vec<(Key, u64)> = {
                let mut queue = self.inner.queue_low.borrow_mut();
                {
                    let queued = self.inner.queued.borrow();
                    queue.retain(|(key, stamp)| queued.get(key) == Some(stamp));
                }
                queue.clone()
            };
            let nearest = entries.iter().enumerate().min_by(|a, b| self.rank_of(&a.1 .0).total_cmp(&self.rank_of(&b.1 .0))).map(|(index, _)| index)?;
            let chosen = entries[nearest].clone();
            let mut queue = self.inner.queue_low.borrow_mut();
            if let Some(position) = queue.iter().position(|entry| entry == &chosen) {
                return Some(queue.swap_remove(position));
            }
            // The chosen one went while its rank was being asked: ask again over what is left.
        }
    }

    /// Marks the cached thing `key` as the most recently used.
    fn touch(&self, key: &Key) {
        let stamp = self.next_stamp();
        self.inner.stamps.borrow_mut().insert(key.clone(), stamp);
        let mut used = self.inner.used.borrow_mut();
        used.push_back((key.clone(), stamp));
        if used.len() > 2 * self.inner.textures.borrow().len() + 64 {
            let stamps = self.inner.stamps.borrow();
            used.retain(|(key, stamp)| stamps.get(key) == Some(stamp));
        }
    }

    /// Frees the slots of jobs that have run past `JOB_DEADLINE`. How many were freed.
    fn reap_slots(&self) -> usize {
        self.inner.slots.borrow_mut().reap(Instant::now(), JOB_DEADLINE)
    }

    /// How many jobs hold a slot now, after freeing the stalled ones.
    fn live_running(&self) -> usize {
        self.reap_slots();
        self.inner.slots.borrow().len()
    }

    /// How many of the running jobs are frame jobs, after freeing the stalled ones.
    fn live_frames(&self) -> usize {
        self.reap_slots();
        self.inner.slots.borrow().frames_len()
    }

    /// Frees the slot `generation` owns, where it still holds it.
    fn release_slot(&self, generation: u64) {
        self.inner.slots.borrow_mut().release(generation);
    }

    /// Starts queued jobs while there is room for them.
    fn start_jobs(&self) {
        while self.live_running() < self.inner.max_jobs.get() && !self.paused() {
            let Some(key) = self.next_wanted() else { return };
            let generation = self.inner.slots.borrow_mut().acquire(key.job == Job::Frames, Instant::now());
            let cancel = Arc::new(AtomicBool::new(false));
            self.inner.cancels.borrow_mut().insert(key.clone(), cancel.clone());
            let guard = JobSlotGuard { thumbnails: self.clone(), generation };
            self.watch_running();
            glib::spawn_future_local(run(self.clone(), key, cancel, guard));
        }
    }

    /// The newest queued job that something on screen still wants. The queue is newest first: items
    /// that just came into view are requested last, so they are made first. A job nothing wants any
    /// more, because its item has scrolled away, is dropped without being made. Frame jobs take at most
    /// `MAX_FRAME_JOBS` of the slots, so the stills of items on screen are not held up behind them.
    fn next_wanted(&self) -> Option<Key> {
        let frames_full = self.live_frames() >= MAX_FRAME_JOBS;
        let mut skipped_frames = Vec::new();
        let found = loop {
            let Some((key, stamp)) = self.pop_newest() else { break None };
            if frames_full && key.job == Job::Frames {
                skipped_frames.push((key, stamp));
                continue;
            }
            self.inner.queued.borrow_mut().remove(&key);
            // Asked with no borrow held, so a `wanted` that asks for a thumbnail again cannot panic on it.
            let wanteds = self
                .inner
                .waiters
                .borrow()
                .get(&key)
                .map(|list| list.iter().map(|waiter| waiter.wanted.clone()).collect::<Vec<_>>());
            let wanted = wanteds.as_ref().is_some_and(|list| list.iter().any(|wanted| wanted()));
            if wanted {
                break Some(key);
            }
            self.inner.waiters.borrow_mut().remove(&key);
        };
        // The skipped frame jobs go back where they were, so they are still the next frames made.
        let mut queue = self.inner.queue.borrow_mut();
        for entry in skipped_frames.into_iter().rev() {
            queue.push_back(entry);
        }
        found
    }

    /// Hands what was made to the requests that still want it. A job that could not be made is remembered, so
    /// it is not tried again, and its requests are told there is nothing.
    fn finish(&self, generation: u64, key: Key, made: Option<Vec<Pixels>>, stopped: bool) {
        self.release_slot(generation);
        self.inner.cancels.borrow_mut().remove(&key);
        if stopped {
            // A job that was stopped made nothing, which is no failure. If something still wants it, it waits its turn again.
            // Asked with no borrow held, so a `wanted` that asks for a thumbnail again cannot panic on it.
            let snapshot: Option<Vec<(Wanted, bool)>> = self
                .inner
                .waiters
                .borrow()
                .get(&key)
                .map(|list| list.iter().map(|waiter| (waiter.wanted.clone(), waiter.urgent)).collect());
            let flags: Vec<(bool, bool)> =
                snapshot.map(|list| list.into_iter().map(|(wanted, urgent)| (wanted(), urgent)).collect()).unwrap_or_default();
            let urgent = flags.iter().any(|(wanted, _)| *wanted).then(|| flags.iter().any(|(_, urgent)| *urgent));
            match urgent {
                Some(urgent) => self.enqueue(key, urgent),
                None => {
                    self.inner.waiters.borrow_mut().remove(&key);
                }
            }
            self.start_jobs();
            return;
        }
        let waiters = self.inner.waiters.borrow_mut().remove(&key).unwrap_or_default();
        let textures: Vec<gdk::Texture> = match made {
            Some(made) => {
                let textures: Vec<gdk::Texture> = made.iter().map(Pixels::texture).collect();
                self.remember(key.clone(), textures.clone());
                textures
            }
            None => {
                self.inner.failed.borrow_mut().insert(key.clone());
                Vec::new()
            }
        };
        let mut held = false;
        for waiter in waiters {
            if (waiter.wanted)() {
                self.hold(&key, waiter.wanted);
                held = true;
                (waiter.on_ready)(&textures);
            }
        }
        // Made for items that have left the screen since, so nothing will say when to let it go.
        if !held && !textures.is_empty() {
            self.unload_soon();
        }
        self.start_jobs();
    }

    /// Keeps what was made in memory, and evicts the least recently used things while over the budget.
    fn remember(&self, key: Key, textures: Vec<gdk::Texture>) {
        let mut bytes = self.inner.bytes.get() + bytes_of(&textures);
        if let Some(replaced) = self.inner.textures.borrow_mut().insert(key.clone(), textures) {
            bytes -= bytes_of(&replaced);
        }
        self.touch(&key);
        let mut cached = self.inner.textures.borrow_mut();
        let mut used = self.inner.used.borrow_mut();
        let mut stamps = self.inner.stamps.borrow_mut();
        while bytes > MAX_BYTES && cached.len() > 1 {
            let Some((old, stamp)) = used.pop_front() else { break };
            if stamps.get(&old) == Some(&stamp) {
                stamps.remove(&old);
                if let Some(removed) = cached.remove(&old) {
                    bytes -= bytes_of(&removed);
                }
            }
        }
        self.inner.bytes.set(bytes);
    }
}

/// The number of threads on the system, the most that thumbnails are made on.
pub fn thread_limit() -> usize {
    std::thread::available_parallelism().map_or(1, |count| count.get())
}

/// The memory the pixels of `textures` take up, at four bytes a pixel.
fn bytes_of(textures: &[gdk::Texture]) -> usize {
    textures
        .iter()
        .map(|texture| {
            texture.intrinsic_width().max(0) as usize * texture.intrinsic_height().max(0) as usize * 4
        })
        .sum()
}

fn key(location: &Location, mtime: i64, size: Size, job: Job) -> Key {
    key_with(location, mtime, size, job, None, None)
}

/// The key of a job, with the frame and crop a video's still is to be made from.
fn key_with(location: &Location, mtime: i64, size: Size, job: Job, frame: Option<i64>, crop: Option<CropRect>) -> Key {
    key_cover(location, mtime, size, job, frame, crop, false)
}

fn key_cover(
    location: &Location,
    mtime: i64,
    size: Size,
    job: Job,
    frame: Option<i64>,
    crop: Option<CropRect>,
    remote_cover: bool,
) -> Key {
    Key {
        location: location.clone(),
        mtime,
        size,
        job,
        frame,
        crop,
        remote_cover,
    }
}

/// The frame chosen for the video at `location`'s thumbnail, if one is.
fn chosen_frame(location: &Location) -> Option<i64> {
    ThumbnailFrames::shared()?.get(location).ok().flatten()
}

/// The crop locked for the video at `path`, if thumbnails are to follow it.
fn chosen_crop(location: &Location, enabled: bool) -> Option<CropRect> {
    enabled.then(|| VideoCrops::shared()?.get(location).ok().flatten()).flatten()
}

/// The decoded pixels of one thumbnail. Decoding happens on a worker thread; only the cheap wrap into a texture
/// happens on the main loop, since a texture cannot leave the main thread.
pub(crate) struct Pixels {
    bytes: glib::Bytes,
    width: i32,
    height: i32,
    stride: usize,
    alpha: bool,
}

impl Pixels {
    /// The pixels of the picture at `location`, decoded in full.
    pub(crate) fn from_file(location: &Location) -> Result<Self, glib::Error> {
        let pixbuf = match location.as_local_path() {
            Some(path) => gdk_pixbuf::Pixbuf::from_file(path)?,
            None => gdk_pixbuf::Pixbuf::from_stream(&contents(location)?, None::<&gio::Cancellable>)?,
        };
        Ok(Self::from_pixbuf(&pixbuf))
    }

    fn from_pixbuf(pixbuf: &gdk_pixbuf::Pixbuf) -> Self {
        Self {
            bytes: pixbuf.read_pixel_bytes(),
            width: pixbuf.width(),
            height: pixbuf.height(),
            stride: pixbuf.rowstride() as usize,
            alpha: pixbuf.has_alpha(),
        }
    }

    /// The pixels of an encoded picture, decoded.
    fn decode(data: &[u8]) -> Option<Self> {
        let stream = gio::MemoryInputStream::from_bytes(&glib::Bytes::from(data));
        gdk_pixbuf::Pixbuf::from_stream(&stream, None::<&gio::Cancellable>).ok().map(|pixbuf| Self::from_pixbuf(&pixbuf))
    }

    pub(crate) fn texture(&self) -> gdk::Texture {
        let format = if self.alpha { gdk::MemoryFormat::R8g8b8a8 } else { gdk::MemoryFormat::R8g8b8 };
        gdk::MemoryTexture::new(self.width, self.height, format, &self.bytes, self.stride).upcast()
    }

    /// The pixels as a pixbuf, for scaling and writing.
    fn pixbuf(&self) -> Option<gdk_pixbuf::Pixbuf> {
        Some(gdk_pixbuf::Pixbuf::from_bytes(
            &self.bytes,
            gdk_pixbuf::Colorspace::Rgb,
            self.alpha,
            8,
            self.width,
            self.height,
            self.stride as i32,
        ))
    }

    /// The pixels scaled to fit a square `size` pixels wide and high, keeping their shape.
    fn scaled(&self, size: i32) -> Option<Self> {
        let longest = self.width.max(self.height).max(1);
        let scale = f64::from(size.max(1)) / f64::from(longest);
        let width = (f64::from(self.width) * scale).round().max(1.0) as i32;
        let height = (f64::from(self.height) * scale).round().max(1.0) as i32;
        let scaled = self.pixbuf()?.scale_simple(width, height, gdk_pixbuf::InterpType::Bilinear)?;
        Some(Self::from_pixbuf(&scaled))
    }

    /// The pixels as a stored JPEG thumbnail, with the metadata a cached thumbnail carries.
    fn jpeg(&self, uri: &str, mtime: i64, frame: Option<i64>, crop: Option<CropRect>) -> Option<Vec<u8>> {
        jpeg_bytes(&self.pixbuf()?, uri, mtime, frame, crop)
    }

    /// The pixels as a stored JPEG thumbnail tagged `tag` for what they were made from.
    fn jpeg_tagged(&self, uri: &str, mtime: i64, tag: &str, crop: Option<CropRect>) -> Option<Vec<u8>> {
        jpeg_bytes_tagged(&self.pixbuf()?, uri, mtime, tag, crop)
    }
}

/// `pixbuf` as JPEG bytes at `JPEG_QUALITY`, flattened onto white, with the metadata a cached thumbnail
/// carries in a comment segment just after the header.
fn jpeg_bytes(pixbuf: &gdk_pixbuf::Pixbuf, uri: &str, mtime: i64, frame: Option<i64>, crop: Option<CropRect>) -> Option<Vec<u8>> {
    jpeg_bytes_tagged(pixbuf, uri, mtime, &frame_tag(frame), crop)
}

fn jpeg_bytes_tagged(pixbuf: &gdk_pixbuf::Pixbuf, uri: &str, mtime: i64, tag: &str, crop: Option<CropRect>) -> Option<Vec<u8>> {
    let encoded = flattened(pixbuf).save_to_bufferv("jpeg", &[("quality", JPEG_QUALITY)]).ok()?;
    let payload = format!(
        "rsimgv\nURI={uri}\nrsimgv::MTime={mtime}\nrsimgv::Frame={tag}\nrsimgv::Crop={}\nSoftware=rsimgv",
        crop_tag(crop)
    );
    Some(comment_jpeg(encoded, payload.as_bytes()))
}

/// `pixbuf` on a white background, because JPEG has no transparency. An opaque picture is itself.
fn flattened(pixbuf: &gdk_pixbuf::Pixbuf) -> gdk_pixbuf::Pixbuf {
    if !pixbuf.has_alpha() {
        return pixbuf.clone();
    }
    let (width, height) = (pixbuf.width(), pixbuf.height());
    let Some(flat) = gdk_pixbuf::Pixbuf::new(gdk_pixbuf::Colorspace::Rgb, false, 8, width, height) else {
        return pixbuf.clone();
    };
    flat.fill(0xffff_ffff);
    pixbuf.composite(
        &flat,
        0,
        0,
        width,
        height,
        0.0,
        0.0,
        1.0,
        1.0,
        gdk_pixbuf::InterpType::Nearest,
        255,
    );
    flat
}

/// `data` with a JPEG comment segment holding `payload` spliced in just after the header, which decoders pass
/// over. A picture that does not start as a JPEG, or a payload too long for one segment, is left as it is: it
/// then reads back with no metadata, so it is remade next time rather than mistaken for current.
fn comment_jpeg(mut data: Vec<u8>, payload: &[u8]) -> Vec<u8> {
    let length = payload.len() + 2;
    if !data.starts_with(&[0xff, 0xd8]) || length > u16::MAX as usize {
        return data;
    }
    let mut segment = vec![0xff, 0xfe, (length >> 8) as u8, length as u8];
    segment.extend_from_slice(payload);
    data.splice(2..2, segment);
    data
}

/// Makes one job on a worker thread, then shows it on the main loop. `cancel` stops it: a program it runs is killed, and
/// what was made, if anything, is let go.
async fn run(thumbnails: Thumbnails, key: Key, cancel: Arc<AtomicBool>, guard: JobSlotGuard) {
    let generation = guard.generation;
    let root = thumbnails.inner.disk_cache.get().then(|| thumbnails.inner.root.clone());
    let work = key.clone();
    let flag = cancel.clone();
    let made = match thumbnails.inner.pool.as_ref().map(|pool| pool.push_future(move || make_cancellable(root.as_deref(), &work, flag))) {
        Some(Ok(made)) => made.await.ok().flatten(),
        Some(Err(error)) => {
            eprintln!("rsimgv: cannot start a thumbnail thread: {error}");
            None
        }
        None => None,
    };
    let stopped = cancel.load(Ordering::Relaxed);
    thumbnails.finish(generation, key, if stopped { None } else { made }, stopped);
    // The slot was freed by `finish` (or by the deadline); the guard's own freeing is then a no-op.
    drop(guard);
}

thread_local! {
    /// The flag that stops the job the thread is making, for the programs it runs to look at.
    static CANCEL: RefCell<Option<Arc<AtomicBool>>> = const { RefCell::new(None) };
}

/// Restores the `CANCEL` a job replaced, on drop — including while unwinding from a panic in the job, so a thread
/// that goes on to another job never sees the stopped job's flag. Holds the value replaced, in case jobs nest.
struct CancelGuard(Option<Arc<AtomicBool>>);

impl Drop for CancelGuard {
    fn drop(&mut self) {
        let previous = self.0.take();
        let _ = CANCEL.try_with(|current| *current.borrow_mut() = previous);
    }
}

/// `make`, with `cancel` set where the programs it runs can see it.
fn make_cancellable(root: Option<&Path>, key: &Key, cancel: Arc<AtomicBool>) -> Option<Vec<Pixels>> {
    if cancel.load(Ordering::Relaxed) {
        return None;
    }
    let previous = CANCEL.with(|current| current.borrow_mut().replace(cancel));
    let _guard = CancelGuard(previous);
    make(root, key)
}

/// The pixels of the largest still thumbnail in the cache under `root` for the file at `path` modified at `mtime`, if there
/// is one larger than `above` pixels. A thumbnail made for another time is not current and is passed over.
fn largest_on_disk(root: &Path, location: &Location, mtime: i64, above: i32, frame: Option<i64>, crop: Option<CropRect>) -> Option<Pixels> {
    let uri = thumbnail_uri(location)?;
    let digest = string_hash(uri.as_str());
    let frame = frame_tag(frame);
    let crop = crop_tag(crop);
    SIZES.iter().rev().filter(|size| **size > above).find_map(|size| {
        let data = std::fs::read(filed(&root.join(size.to_string()), &format!("{digest}.jpg"))).ok()?;
        let stored = thumb_text(&data, "rsimgv::Frame").unwrap_or("auto");
        // With no frame chosen, a still made from another system's cover is the thumbnail wanted.
        (thumb_text(&data, "rsimgv::MTime")?.parse::<i64>().ok()? == mtime
            && (stored == frame.as_str() || (frame == "auto" && stored == "cover"))
            && thumb_text(&data, "rsimgv::Crop").unwrap_or("auto") == crop.as_str())
        .then(|| Pixels::decode(&data))
        .flatten()
    })
}

/// The PNG bytes, and the size in pixels, of the largest cached still thumbnail of the file at `path`, as it is now, that is
/// at most `max_size` pixels across. Nothing is made, so `None` for a file that has not been thumbnailed to that size or
/// less, or whose thumbnails are not kept on the disk. Thumbnails are stored as JPEGs and given back as PNG, as they
/// always have been.
pub fn cached_still_png(location: &Location, max_size: i32) -> Option<(i32, Vec<u8>)> {
    let crop_video = crate::settings::app_settings().boolean("thumbnails.crop-video");
    cached_still_png_with(location, max_size, stamp(location), crop_video)
}

/// As `cached_still_png`, with the file's stamp and whether video stills follow the crop taken as given
/// instead of read here. Reading them needs the main thread (the settings and the file store are per-thread
/// there), so a caller on a worker thread snapshots them first and asks with the snapshot.
pub fn cached_still_png_with(location: &Location, max_size: i32, stamp: i64, crop_video: bool) -> Option<(i32, Vec<u8>)> {
    let uri = thumbnail_uri(location)?;
    let digest = string_hash(uri.as_str());
    let stamp = stamp.to_string();
    let frame = frame_tag(chosen_frame(location));
    let crop = crop_tag(chosen_crop(location, crop_video));
    let root = glib::user_cache_dir().join("rsimgv");
    let found: Vec<(i32, Vec<u8>)> = SIZES
        .iter()
        .filter_map(|&pixels| {
            let data = std::fs::read(filed(&root.join(pixels.to_string()), &format!("{digest}.jpg"))).ok()?;
            let stored = thumb_text(&data, "rsimgv::Frame").unwrap_or("auto");
            (thumb_text(&data, "rsimgv::MTime") == Some(stamp.as_str())
                && (stored == frame.as_str() || (frame == "auto" && stored == "cover"))
                && thumb_text(&data, "rsimgv::Crop").unwrap_or("auto") == crop.as_str())
            .then(|| Pixels::decode(&data))
            .flatten()
            .and_then(|decoded| decoded.pixbuf()?.save_to_bufferv("png", &[]).ok())
            .map(|png| (pixels, png))
        })
        .collect();
    found.into_iter().rev().find(|(pixels, _)| *pixels <= max_size)
}

/// The pixels of a job: from the cache under `root` where they are current, or made and cached now. With no `root`,
/// they are made without touching the disk. `None` if the file cannot be decoded.
fn make(root: Option<&Path>, key: &Key) -> Option<Vec<Pixels>> {
    let uri = thumbnail_uri(&key.location)?;
    let digest = string_hash(uri.as_str());
    match key.job {
        Job::Still(media) => {
            let frame = (media == Media::Video).then_some(key.frame).flatten();
            let crop = (media == Media::Video).then_some(key.crop).flatten();
            let file = root.map(|root| filed(&root.join(key.size.dir_name()), &format!("{digest}.jpg")));
            let auto_tag = source_tag(frame, false);
            let cover_tag = source_tag(frame, true);
            if key.remote_cover {
                // A cover already fetched is used as it is. Otherwise the picture another system holds
                // for the file is fetched now, ahead of one made from the video itself.
                if let Some(pixels) = file.as_deref().and_then(|file| cached_pixels(file, key.mtime, &cover_tag, crop)) {
                    return Some(vec![pixels]);
                }
                if let Some(cover) = remote_cover_pixels(&key.location, key.size) {
                    if let (Some(file), Some(data)) = (file.as_deref(), cover.jpeg_tagged(&uri, key.mtime, &cover_tag, crop)) {
                        let _ = write_atomically(file, &data);
                        remove_png_sibling(file);
                    }
                    return Some(vec![cover]);
                }
            }
            if let Some(file) = file.as_deref() {
                // A thumbnail already made is used as it is.
                if let Some(pixels) = cached_pixels(file, key.mtime, &auto_tag, crop) {
                    return Some(vec![pixels]);
                }
                // Otherwise the next size up is scaled down, so the source is not read again.
                if let Some(bigger) = next_cached_still(root?, &digest, key.mtime, &auto_tag, crop, key.size) {
                    let scaled = bigger.scaled(key.size.pixels())?;
                    if let Some(data) = scaled.jpeg(&uri, key.mtime, frame, crop) {
                        let _ = write_atomically(file, &data);
                        remove_png_sibling(file);
                    }
                    return Some(vec![scaled]);
                }
            }
            let still = cached_or_made(file.as_deref(), &uri, key.mtime, &auto_tag, crop, || still_pixbuf(&key.location, key.size, media, frame, crop))?;
            Some(vec![still])
        }
        Job::Frames => {
            let duration = duration_of(root, &digest, &key.location, key.mtime)?;
            // Frames are spread evenly through the video, at most a second apart, and at most MAX_FRAMES.
            let count = (duration as usize).clamp(1, MAX_FRAMES);
            // A frame that cannot be made is left out, and the others still play.
            let frames: Vec<Pixels> = (0..count)
                .filter_map(|index| {
                    let file = root.map(|root| filed(&root.join("frames").join(key.size.dir_name()), &format!("{digest}-{index}.jpg")));
                    let at = duration * (index as f64 + 0.5) / count as f64;
                    cached_or_made(file.as_deref(), &uri, key.mtime, "auto", None, || {
                        frame_pixbuf(&blocking::local_copy(&key.location).ok()?, at, key.size, None)
                    })
                })
                .collect();
            (!frames.is_empty()).then_some(frames)
        }
    }
}

/// The tag a cached still carries for what it was made from: the frame number chosen for it, `auto` for
/// the frame a tenth of the way in, and `cover` for a picture another system holds for the file.
fn source_tag(frame: Option<i64>, remote_cover: bool) -> String {
    if remote_cover {
        "cover".to_owned()
    } else {
        frame_tag(frame)
    }
}

/// The next size up from `size` whose cached still is tagged `tag`, if there is one.
fn next_cached_still(root: &Path, digest: &str, mtime: i64, tag: &str, crop: Option<CropRect>, size: Size) -> Option<Pixels> {
    let position = SIZES.iter().position(|candidate| *candidate == size.pixels())?;
    SIZES.iter().skip(position + 1).find_map(|&pixels| {
        cached_pixels(&filed(&root.join(pixels.to_string()), &format!("{digest}.jpg")), mtime, tag, crop)
    })
}

/// The pixels of the cached thumbnail at `file`, if it was made from the file at `mtime`, tagged `tag` and
/// cropped `crop`.
fn cached_pixels(file: &Path, mtime: i64, tag: &str, crop: Option<CropRect>) -> Option<Pixels> {
    let data = std::fs::read(file).ok()?;
    (thumb_text(&data, "rsimgv::MTime")?.parse::<i64>().ok()? == mtime
        && thumb_text(&data, "rsimgv::Frame").unwrap_or("auto") == tag
        && thumb_text(&data, "rsimgv::Crop").unwrap_or("auto") == crop_tag(crop))
    .then(|| Pixels::decode(&data))
    .flatten()
}

/// Sends `texture` as the picture another system holds for the file at `location`, where it has one to
/// replace, in the background: the frame chosen for a video's thumbnail, as a Stash scene's cover image.
fn push_remote_cover(location: &Location, texture: &gdk::Texture) {
    let Some(bytes) = texture_jpeg(texture) else { return };
    let location = location.clone();
    glib::spawn_future_local(async move {
        if crate::vfs::cover_editable(&location) {
            if let Err(err) = crate::vfs::set_remote_cover(&location, &bytes).await {
                eprintln!("rsimgv: could not send the thumbnail frame as the cover image: {err}");
            }
        }
    });
}

/// `texture` as JPEG bytes, for sending away as another system's cover image.
fn texture_jpeg(texture: &gdk::Texture) -> Option<Vec<u8>> {
    let mut downloader = gdk::TextureDownloader::new(texture);
    downloader.set_format(gdk::MemoryFormat::R8g8b8a8Premultiplied);
    let (bytes, stride) = downloader.download_bytes();
    let pixels = Pixels {
        bytes,
        width: texture.intrinsic_width(),
        height: texture.intrinsic_height(),
        stride,
        alpha: true,
    };
    flattened(&pixels.pixbuf()?).save_to_bufferv("jpeg", &[("quality", JPEG_QUALITY)]).ok()
}

/// The pixels of the picture another system holds for the file at `location`, scaled to `size`, where it has
/// one: such as a Stash scene's cover image, fetched as encoded image bytes.
fn remote_cover_pixels(location: &Location, size: Size) -> Option<Pixels> {
    let bytes = blocking::remote_cover(location)?;
    Pixels::decode(&bytes)?.scaled(size.pixels())
}

/// The still thumbnail's picture: the picture scaled down, or a frame a tenth of the way into a video, or the frame
/// chosen for it.
fn still_pixbuf(location: &Location, size: Size, media: Media, frame: Option<i64>, crop: Option<CropRect>) -> Option<gdk_pixbuf::Pixbuf> {
    match media {
        Media::Picture => {
            let pixels = size.pixels();
            match location.as_local_path() {
                Some(path) => gdk_pixbuf::Pixbuf::from_file_at_scale(path, pixels, pixels, true).ok(),
                None => {
                    let stream = contents(location).ok()?;
                    gdk_pixbuf::Pixbuf::from_stream_at_scale(&stream, pixels, pixels, true, None::<&gio::Cancellable>).ok()
                }
            }
        }
        Media::Video => {
            // `ffmpeg` needs a path, so a video without one is copied to the cache.
            let path = blocking::local_copy(location).ok()?;
            match frame {
                Some(frame) => chosen_frame_pixbuf(&path, frame, size, crop),
                None => {
                    let at = video_duration(&path).map_or(0.0, |duration| duration * 0.1);
                    frame_pixbuf(&path, at, size, crop)
                }
            }
        }
    }
}

/// The name a thumbnail of the file at `location` is kept under and records: for a local file the URI that other
/// programs give it, so their thumbnails and these name it alike.
fn thumbnail_uri(location: &Location) -> Option<String> {
    match location.as_local_path() {
        Some(path) => glib::filename_to_uri(path, None).ok().map(String::from),
        None => Some(location.uri().to_owned()),
    }
}

/// The contents of the file at `location`, as a stream for decoding a picture from.
fn contents(location: &Location) -> Result<gio::MemoryInputStream, glib::Error> {
    let data = blocking::read(location).map_err(|err| glib::Error::new(gio::IOErrorEnum::Failed, &err.to_string()))?;
    Ok(gio::MemoryInputStream::from_bytes(&glib::Bytes::from_owned(data)))
}

/// The frame numbered `frame` of the video at `path`, scaled to fit the size class. The frame is selected by the
/// decoder's own count, so the same number always gives the same frame whatever the frame rate is.
fn chosen_frame_pixbuf(path: &Path, frame: i64, size: Size, crop: Option<CropRect>) -> Option<gdk_pixbuf::Pixbuf> {
    let pixels = size.pixels();
    let filter = format!(
        "select=eq(n\\,{}),{}{SQUARE_PIXELS}scale={pixels}:{pixels}:force_original_aspect_ratio=decrease",
        frame.max(0),
        crop_filter(crop)
    );
    let png = run_tool(
        Command::new("ffmpeg")
            .args(["-v", "error", "-i"])
            .arg(path)
            .args(["-vf", &filter, "-frames:v", "1", "-f", "image2pipe", "-c:v", "png", "-"]),
    )?;
    if png.is_empty() {
        return None;
    }
    let stream = gio::MemoryInputStream::from_bytes(&glib::Bytes::from_owned(png));
    gdk_pixbuf::Pixbuf::from_stream(&stream, None::<&gio::Cancellable>).ok()
}

/// The ffmpeg filters that stretch a frame by the video's sample aspect ratio, so it has the shape it is shown with. They
/// come after the crop, which is in the video's own pixels, and before the fit, which does not look at the sample aspect.
const SQUARE_PIXELS: &str = "scale=trunc(iw*sar):ih,setsar=1,";

/// The ffmpeg filter that crops to `crop` first, or nothing.
fn crop_filter(crop: Option<CropRect>) -> String {
    crop.map_or_else(String::new, |crop| format!("crop=w={}:h={}:x={}:y={},", crop.width, crop.height, crop.left, crop.top))
}

/// The frame of the video at `path` at `seconds`, scaled to fit the size class, cropped to `crop` first if there is one.
fn frame_pixbuf(path: &Path, seconds: f64, size: Size, crop: Option<CropRect>) -> Option<gdk_pixbuf::Pixbuf> {
    let pixels = size.pixels();
    let filter = format!("{}{SQUARE_PIXELS}scale={pixels}:{pixels}:force_original_aspect_ratio=decrease", crop_filter(crop));
    let png = run_tool(
        Command::new("ffmpeg")
            .args(["-v", "error", "-ss", &format!("{seconds:.3}"), "-i"])
            .arg(path)
            .args(["-frames:v", "1", "-vf", &filter, "-f", "image2pipe", "-c:v", "png", "-"]),
    )?;
    if png.is_empty() {
        return None;
    }
    let stream = gio::MemoryInputStream::from_bytes(&glib::Bytes::from_owned(png));
    gdk_pixbuf::Pixbuf::from_stream(&stream, None::<&gio::Cancellable>).ok()
}

/// The length of the video at `path` in seconds. It is read from the record kept for the video under `root` while the
/// file has the modification time `mtime`, so a video whose frames are cached is not probed again. Otherwise `ffprobe`
/// is asked, and the answer is recorded. With no `root`, `ffprobe` is always asked.
fn duration_of(root: Option<&Path>, digest: &str, location: &Location, mtime: i64) -> Option<f64> {
    let probed = || video_duration(&blocking::local_copy(location).ok()?);
    let Some(root) = root else { return probed() };
    let record = filed(&root.join("durations"), digest);
    if let Ok(text) = std::fs::read_to_string(&record) {
        let mut lines = text.lines();
        if lines.next().and_then(|line| line.parse::<i64>().ok()) == Some(mtime) {
            if let Some(seconds) = lines.next().and_then(|line| line.parse::<f64>().ok()) {
                return Some(seconds);
            }
        }
    }
    let seconds = probed()?;
    // A record that cannot be written only costs the next run its probe.
    let _ = write_atomically(&record, format!("{mtime}\n{seconds}\n").as_bytes());
    Some(seconds)
}

/// The length of the video at `path` in seconds, if `ffprobe` knows it.
fn video_duration(path: &Path) -> Option<f64> {
    let output = run_tool(Command::new("ffprobe").args(["-v", "error", "-show_entries", "format=duration", "-of", "csv=p=0"]).arg(path))?;
    String::from_utf8_lossy(&output)
        .trim()
        .parse::<f64>()
        .ok()
        .filter(|seconds| *seconds > 0.0)
}

/// The standard output of `command` if it succeeds within `TOOL_TIMEOUT`.
fn run_tool(command: &mut Command) -> Option<Vec<u8>> {
    run_program(command).ok().flatten()
}

/// What `command` wrote to its standard output, or `None` if it reported failure. An error is returned when it cannot
/// be run, takes longer than `TOOL_TIMEOUT`, or writes more than `MAX_OUTPUT_BYTES`: such a run, and everything it
/// started, is killed, so a stalled file does not hold its job slot for good.
pub(crate) fn run_program(command: &mut Command) -> std::io::Result<Option<Vec<u8>>> {
    run_within(command, TOOL_TIMEOUT)
}

fn run_within(command: &mut Command, timeout: Duration) -> std::io::Result<Option<Vec<u8>>> {
    let too_large = || std::io::Error::new(std::io::ErrorKind::InvalidData, "the program's output was too large");
    // In its own process group, so stopping it stops everything it started as well: a shell that launched the tool
    // must not leave the tool behind, running on and holding the output pipe after the shell is killed. Its stdin
    // is /dev/null, not the terminal it inherits: alone in its group the tool is a background group, and one that
    // touches the terminal — ffmpeg polls stdin for commands — is stopped by the kernel (SIGTTIN/SIGTTOU) before
    // it does any work, and sits stopped until the timeout above kills it.
    let mut child = command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).process_group(0).spawn()?;
    let mut stdout = child.stdout.take().ok_or(std::io::ErrorKind::BrokenPipe)?;
    let (sender, receiver) = mpsc::channel();
    let overflow = Arc::new(AtomicBool::new(false));
    let reader_overflow = overflow.clone();
    // The output is read while the program runs, so a large frame does not fill the pipe and stall it. Reading
    // stops past `MAX_OUTPUT_BYTES`, which the loop below sees at once and stops the program for.
    let reader = std::thread::spawn(move || {
        let mut data = Vec::new();
        let mut chunk = [0u8; 8192];
        let outcome = loop {
            match stdout.read(&mut chunk) {
                Ok(0) => break Ok(data),
                Ok(read) => {
                    if data.len() + read > MAX_OUTPUT_BYTES {
                        reader_overflow.store(true, Ordering::Relaxed);
                        break Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "the program's output was too large"));
                    }
                    data.extend_from_slice(&chunk[..read]);
                }
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(err) => break Err(err),
            }
        };
        let _ = sender.send(outcome);
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        if overflow.load(Ordering::Relaxed) {
            kill_group(&mut child);
            let _ = child.wait();
            let _ = collect_reader(&receiver, reader);
            return Err(too_large());
        }
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= deadline {
            kill_group(&mut child);
            let _ = child.wait();
            let _ = collect_reader(&receiver, reader);
            return Err(std::io::ErrorKind::TimedOut.into());
        }
        // A job that was stopped does not wait for its program, which is killed.
        if CANCEL.with(|current| current.borrow().as_ref().is_some_and(|flag| flag.load(Ordering::Relaxed))) {
            kill_group(&mut child);
            let _ = child.wait();
            let _ = collect_reader(&receiver, reader);
            return Err(std::io::ErrorKind::Interrupted.into());
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let data = collect_reader(&receiver, reader)?;
    Ok(status.success().then_some(data))
}

/// Kills the process group `child` leads (`process_group` in `run_within`), falling back to the child itself should
/// there be no group to kill. The child's pid cannot have been reused against it: until it is waited for it is a
/// running child or a zombie, and process ids are not recycled while either exists.
fn kill_group(child: &mut std::process::Child) {
    // Process ids fit an `i32` with room to spare on any Linux system (pid_max is well below 2^31).
    let group = -(child.id() as i32);
    let killed = unsafe { libc::kill(group, libc::SIGKILL) };
    if killed != 0 {
        let _ = child.kill();
    }
}

/// Takes what the output reader produced, waiting at most `READER_JOIN_TIMEOUT` for it: once the program and its
/// group are dead the pipe closes and the reader ends at once, so a reader still going after that is holding onto
/// a pipe a process outside the group kept open, and is left to end when it closes rather than holding this
/// thread (and the job slot) hostage. Its send then simply finds no receiver.
fn collect_reader(
    receiver: &mpsc::Receiver<std::io::Result<Vec<u8>>>,
    reader: std::thread::JoinHandle<()>,
) -> std::io::Result<Vec<u8>> {
    match receiver.recv_timeout(READER_JOIN_TIMEOUT) {
        Ok(outcome) => {
            let _ = reader.join();
            outcome
        }
        Err(mpsc::RecvTimeoutError::Timeout) => {
            Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "the program's output reader did not finish"))
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            let _ = reader.join();
            Err(std::io::Error::other("the output reader panicked"))
        }
    }
}

/// A stamp of when the file at `location` was last modified: its time in nanoseconds since the epoch, or 0 if it is not
/// known. Thumbnails are kept for the stamp they were made at, so a rewrite within the same second is not missed. A file
/// that is not local is not asked about, since that could stall the interface: its time is the one its folder's listing
/// gave, to the second. For the main thread, except for local files.
pub fn stamp(location: &Location) -> i64 {
    match location.as_local_path() {
        Some(path) => std::fs::metadata(path)
            .and_then(|metadata| metadata.modified())
            .ok()
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |duration| duration.as_nanos() as i64),
        None => FileStore::shared().peek(location).map_or(0, |entry| entry.modified() as i64 * 1_000_000_000),
    }
}

/// The tag a thumbnail's metadata holds for the frame it was made from: the frame number, or `auto` for the default frame.
fn frame_tag(frame: Option<i64>) -> String {
    frame.map_or_else(|| "auto".to_owned(), |frame| frame.to_string())
}

/// The tag a thumbnail's metadata holds for the crop it was made from: its rectangle, or `auto` for the whole picture.
fn crop_tag(crop: Option<CropRect>) -> String {
    crop.map_or_else(|| "auto".to_owned(), |crop| format!("{}:{}:{}:{}", crop.width, crop.height, crop.left, crop.top))
}

/// The pixels at `file` if they were made from the file at `mtime` and tagged `tag`. Otherwise the pixbuf from
/// `produce`, saved as a thumbnail with its metadata, and cached at `file`. With no `file`, just the pixbuf from `produce`.
fn cached_or_made(
    file: Option<&Path>,
    uri: &str,
    mtime: i64,
    tag: &str,
    crop: Option<CropRect>,
    produce: impl FnOnce() -> Option<gdk_pixbuf::Pixbuf>,
) -> Option<Pixels> {
    let Some(file) = file else { return produce().map(|picture| Pixels::from_pixbuf(&picture)) };
    if let Some(pixels) = cached_pixels(file, mtime, tag, crop) {
        return Some(pixels);
    }

    let picture = produce()?;
    let data = jpeg_bytes_tagged(&picture, uri, mtime, tag, crop)?;
    // A cache that cannot be written only costs the next run its decode.
    let _ = write_atomically(file, &data);
    remove_png_sibling(file);
    Some(Pixels::from_pixbuf(&picture))
}

/// The value of `keyword` in the metadata a cached thumbnail carries, read without decoding the picture:
/// a `keyword=value` line in a JPEG's comment segment, or in a PNG's `keyword` tEXt chunk, as an older
/// rsimgv stored them.
fn thumb_text<'a>(data: &'a [u8], keyword: &str) -> Option<&'a str> {
    if data.starts_with(&[0xff, 0xd8]) {
        jpeg_text(data, keyword)
    } else {
        png_text(data, keyword)
    }
}

/// The value of `keyword` in the comment segment of the JPEG `data`: its `keyword=value` lines. The segments
/// before the picture data are walked, so the search stops at the start of the compressed data.
fn jpeg_text<'a>(data: &'a [u8], keyword: &str) -> Option<&'a str> {
    let wanted = format!("{keyword}=");
    let mut rest = data.get(2..)?;
    while rest.len() >= 4 {
        if rest[0] != 0xff {
            return None;
        }
        let marker = rest[1];
        if marker == 0xda || marker == 0xd9 {
            return None;
        }
        if marker == 0x01 || (0xd0..=0xd8).contains(&marker) {
            // A marker with no length of its own, such as a restart marker.
            rest = rest.get(2..)?;
            continue;
        }
        let length = u16::from_be_bytes(rest[2..4].try_into().ok()?) as usize;
        if length < 2 {
            return None;
        }
        let body = rest.get(4..2 + length)?;
        if marker == 0xfe {
            for line in body.split(|&byte| byte == b'\n') {
                if let Some(value) = line.strip_prefix(wanted.as_bytes()) {
                    return std::str::from_utf8(value).ok();
                }
            }
        }
        rest = rest.get(2 + length..)?;
    }
    None
}

/// The text of the `keyword` tEXt chunk in the PNG `data`, read from the chunk headers without decoding the
/// picture. Text chunks come before the picture data, so the search stops there.
fn png_text<'a>(data: &'a [u8], keyword: &str) -> Option<&'a str> {
    const SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";
    let mut rest = data.strip_prefix(SIGNATURE)?;
    while rest.len() >= 12 {
        let length = u32::from_be_bytes(rest[..4].try_into().ok()?) as usize;
        let kind = &rest[4..8];
        let body = rest.get(8..8 + length)?;
        match kind {
            b"tEXt" => {
                let mut parts = body.splitn(2, |&byte| byte == 0);
                if parts.next()? == keyword.as_bytes() {
                    return std::str::from_utf8(parts.next()?).ok();
                }
            }
            b"IDAT" | b"IEND" => return None,
            _ => {}
        }
        rest = rest.get(12 + length..)?;
    }
    None
}

/// The path of the cache file `name` in `folder`, filed under the first two characters of its name, so that no folder
/// holds very many files: `folder/<first>/<second>/<name>`. Names start with a hex digest, so they are ASCII.
fn filed(folder: &Path, name: &str) -> PathBuf {
    folder.join(&name[..1]).join(&name[1..2]).join(name)
}

/// Takes away the PNG thumbnail at `file`'s place, as an older rsimgv stored it there: a JPEG has replaced
/// it, and the PNG's space is given back now rather than at the sweep.
fn remove_png_sibling(file: &Path) {
    let _ = std::fs::remove_file(file.with_extension("png"));
}

/// Writes `data` to `file` through a temporary file, so a reader never sees half of it.
pub(super) fn write_atomically(file: &Path, data: &[u8]) -> std::io::Result<()> {
    let dir = file.parent().ok_or(std::io::ErrorKind::InvalidInput)?;
    DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    crate::storage::atomic_file::write(file, data)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fresh folder for one test: its cache directory, and the path of a file in it.
    /// The one file under `dir`, at any depth.
    fn only_file(dir: &Path) -> PathBuf {
        let mut files = Vec::new();
        let mut folders = vec![dir.to_path_buf()];
        while let Some(folder) = folders.pop() {
            for entry in std::fs::read_dir(&folder).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    folders.push(path);
                } else {
                    files.push(path);
                }
            }
        }
        assert_eq!(files.len(), 1, "one file under {dir:?}");
        files.pop().unwrap()
    }

    fn folder(name: &str) -> (PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("rsimgv-thumbs-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        (dir.join("cache"), dir)
    }

    fn picture(dir: &Path, width: i32, height: i32) -> PathBuf {
        let path = dir.join("picture.png");
        let pixbuf = gdk_pixbuf::Pixbuf::new(gdk_pixbuf::Colorspace::Rgb, false, 8, width, height).unwrap();
        pixbuf.fill(0x3366ccff);
        pixbuf.savev(&path, "png", &[]).unwrap();
        path
    }

    /// A short test video, or `None` when `ffmpeg` is not installed.
    fn video(dir: &Path) -> Option<PathBuf> {
        let path = dir.join("clip.mkv");
        let status = Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-f", "lavfi", "-i", "testsrc=duration=4:size=320x240:rate=10", "-c:v", "mpeg4"])
            .arg(&path)
            .status()
            .ok()?;
        status.success().then_some(path)
    }

    #[test]
    fn makes_a_thumbnail_once_and_reuses_it_while_the_picture_is_unchanged() {
        let (root, dir) = folder("reuse");
        let path = picture(&dir, 600, 300);
        let key = |mtime| key(&Location::local(&path), mtime, Size::for_pixels(128), Job::Still(Media::Picture));
        let first = make(Some(&root), &key(1000)).expect("made");
        let file = only_file(&root.join("128"));
        let made = gdk_pixbuf::Pixbuf::from_file(&file).unwrap();
        assert!(made.width() <= 128 && made.height() <= 128);
        assert_eq!(made.option("tEXt::rsimgv::MTime").as_deref(), Some("1000"));
        assert!(made.option("tEXt::Thumb::URI").unwrap().starts_with("file://"));

        // Same modification time: the cached file is used, so it is not rewritten.
        let modified = std::fs::metadata(&file).unwrap().modified().unwrap();
        let again = make(Some(&root), &key(1000)).expect("read");
        assert_eq!(first[0].bytes.as_ref(), again[0].bytes.as_ref());
        assert_eq!(std::fs::metadata(&file).unwrap().modified().unwrap(), modified);

        // A changed picture makes a new thumbnail.
        make(Some(&root), &key(2000)).expect("remade");
        let remade = gdk_pixbuf::Pixbuf::from_file(&file).unwrap();
        assert_eq!(remade.option("tEXt::rsimgv::MTime").as_deref(), Some("2000"));
    }

    #[test]
    fn without_the_cache_a_thumbnail_is_made_without_touching_the_disk() {
        let (root, dir) = folder("no-cache");
        let path = picture(&dir, 600, 300);
        let key = key(&Location::local(&path), 1000, Size::for_pixels(128), Job::Still(Media::Picture));
        let made = make(None, &key).expect("made");
        assert!(made[0].width <= 128 && made[0].height <= 128);
        assert!(!root.exists(), "nothing is written");

        // What the cache holds is not read either: a thumbnail cached for the same time is passed over.
        make(Some(&root), &key).expect("cached");
        let file = only_file(&root.join("128"));
        std::fs::write(&file, b"not a thumbnail").unwrap();
        assert!(make(None, &key).is_some());
        assert_eq!(std::fs::read(&file).unwrap(), b"not a thumbnail", "nothing is rewritten");
    }

    #[test]
    fn a_cached_thumbnail_can_be_requested_again_from_its_callback() {
        // The cache is not borrowed while a callback runs, so a callback may ask for another thumbnail.
        let (root, dir) = folder("reentrant");
        let path = picture(&dir, 16, 16);
        let key = key(&Location::local(&path), 1, Size::for_pixels(128), Job::Still(Media::Picture));
        let thumbnails = Thumbnails::with_root(root);
        thumbnails.remember(key.clone(), vec![Pixels::from_file(&Location::local(&path)).expect("read").texture()]);
        let again = thumbnails.clone();
        let seen = Rc::new(Cell::new(0));
        let counted = seen.clone();
        // A context of its own, so a job left behind does not outlive the test on the process's context.
        glib::MainContext::new()
            .with_thread_default(|| {
                thumbnails.request(key.clone(), None, || true, move |_| {
                    again.request(key.clone(), None, || true, move |textures| counted.set(textures.len()));
                });
            })
            .expect("a fresh main context is not owned");
        assert_eq!(seen.get(), 1);
    }

    #[test]
    fn the_newest_wanted_job_goes_first_and_unwanted_ones_are_dropped() {
        let thumbnails = Thumbnails::with_root(PathBuf::new());
        let job = |name: &str| key(&Location::local(name), 1, Size::for_pixels(128), Job::Still(Media::Picture));
        let waiter = |wanted: bool| Waiter {
            wanted: Rc::new(move || wanted),
            urgent: true,
            rank: None,
            on_ready: Box::new(|_| {}),
        };
        let (old, scrolled_away, newest) = (job("old.png"), job("away.png"), job("new.png"));
        {
            let mut waiters = thumbnails.inner.waiters.borrow_mut();
            waiters.insert(old.clone(), vec![waiter(true)]);
            waiters.insert(scrolled_away.clone(), vec![waiter(false)]);
            waiters.insert(newest.clone(), vec![waiter(true)]);
        }
        for job in [old.clone(), scrolled_away.clone(), newest.clone()] {
            thumbnails.enqueue(job, true);
        }

        assert!(thumbnails.next_wanted() == Some(newest));
        assert!(thumbnails.next_wanted() == Some(old));
        assert!(thumbnails.next_wanted().is_none());
        assert!(!thumbnails.inner.waiters.borrow().contains_key(&scrolled_away));
    }

    #[test]
    fn jobs_for_things_on_screen_go_before_the_rest_whatever_the_order() {
        let thumbnails = Thumbnails::with_root(PathBuf::new());
        let job = |name: &str| key(&Location::local(name), 1, Size::for_pixels(128), Job::Still(Media::Picture));
        let waiter = |urgent: bool| Waiter { wanted: Rc::new(|| true), urgent, rank: None, on_ready: Box::new(|_| {}) };
        let (visible, near, far) = (job("visible.png"), job("near.png"), job("far.png"));
        {
            let mut waiters = thumbnails.inner.waiters.borrow_mut();
            waiters.insert(visible.clone(), vec![waiter(true)]);
            let ranked = |distance: f64| Waiter { wanted: Rc::new(|| true), urgent: false, rank: Some(Rc::new(move || distance)), on_ready: Box::new(|_| {}) };
            waiters.insert(near.clone(), vec![ranked(1.0)]);
            waiters.insert(far.clone(), vec![ranked(9.0)]);
        }
        // The far one is asked for first, then the near one, then the one on screen, so they come out near-first after it.
        thumbnails.enqueue(far.clone(), false);
        thumbnails.enqueue(near.clone(), false);
        thumbnails.enqueue(visible.clone(), true);
        assert!(thumbnails.next_wanted() == Some(visible));
        assert!(thumbnails.next_wanted() == Some(near.clone()), "the nearest of the rest goes next, whatever the order asked");
        // Asked for again from the screen, the far one jumps ahead of anything left waiting.
        thumbnails.enqueue(job("later.png"), false);
        thumbnails.enqueue(far.clone(), true);
        assert!(thumbnails.next_wanted() == Some(far));
    }

    #[test]
    fn the_levels_reach_further_and_wake_up_for_playback() {
        let pages: Vec<Option<f64>> = Aggression::ALL.iter().map(|level| level.pages()).collect();
        assert_eq!(pages, [Some(0.0), Some(1.0), Some(2.0), Some(4.0), None]);
        assert!(!Aggression::Standard.works_during_playback() && Aggression::Increased.works_during_playback() && Aggression::Extreme.works_during_playback());
        assert_eq!(Aggression::from_name("high"), Aggression::High);
        assert_eq!(Aggression::from_name("nonsense"), Aggression::Standard);
        assert!(Aggression::ALL.iter().all(|level| Aggression::from_name(level.name()) == *level));
    }

    #[test]
    fn asking_again_drops_the_requests_that_no_longer_want_it() {
        let thumbnails = Thumbnails::with_root(PathBuf::new());
        let job = key(&Location::local("picture.png"), 1, Size::for_pixels(128), Job::Still(Media::Picture));
        let waiter = |wanted: bool| Waiter {
            wanted: Rc::new(move || wanted),
            urgent: true,
            rank: None,
            on_ready: Box::new(|_| {}),
        };
        thumbnails.inner.waiters.borrow_mut().insert(job.clone(), vec![waiter(false), waiter(true), waiter(false)]);

        // A context of its own, so the job it starts does not outlive the test on the process's context.
        glib::MainContext::new()
            .with_thread_default(|| thumbnails.request(job.clone(), None, || true, |_| {}))
            .expect("a fresh main context is not owned");

        assert_eq!(thumbnails.inner.waiters.borrow()[&job].len(), 2);
    }

    #[test]
    fn a_program_that_takes_too_long_is_stopped() {
        let outcome = run_within(Command::new("sleep").arg("30"), Duration::from_millis(50));
        assert_eq!(outcome.unwrap_err().kind(), std::io::ErrorKind::TimedOut);
    }

    #[test]
    fn a_program_is_told_apart_from_its_failure() {
        let output = run_program(Command::new("sh").args(["-c", "printf done"])).unwrap();
        assert_eq!(output.as_deref(), Some(&b"done"[..]));
        assert_eq!(run_program(&mut Command::new("false")).unwrap(), None);
        assert!(run_program(&mut Command::new("rsimgv-no-such-program")).is_err());
    }

    #[test]
    fn a_program_that_writes_too_much_is_stopped() {
        // More than `MAX_OUTPUT_BYTES`, said to a program that exits happily: the amount alone stops it.
        let outcome = run_within(Command::new("sh").args(["-c", "head -c 20000000 /dev/zero"]), Duration::from_secs(5));
        assert_eq!(outcome.unwrap_err().kind(), std::io::ErrorKind::InvalidData);
    }

    #[test]
    fn stopping_a_program_stops_what_it_started() {
        let (_root, dir) = folder("group-kill");
        let pid_file = dir.join("sleep.pid");
        let script = format!("sleep 30 & echo $! > {}; wait", pid_file.display());
        let outcome = run_within(Command::new("sh").args(["-c", &script]), Duration::from_millis(100));
        assert_eq!(outcome.unwrap_err().kind(), std::io::ErrorKind::TimedOut);

        // The grandchild is in the shell's process group, so it was killed with the shell rather than left
        // asleep — holding the output pipe open — after it.
        let mut pid = None;
        let deadline = Instant::now() + Duration::from_secs(2);
        while pid.is_none() && Instant::now() < deadline {
            pid = std::fs::read_to_string(&pid_file).ok().and_then(|text| text.trim().parse::<u32>().ok());
            if pid.is_none() {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        let pid = pid.expect("the shell wrote its child's pid");
        let alive = |pid: u32| Path::new(&format!("/proc/{pid}")).exists();
        let deadline = Instant::now() + Duration::from_secs(2);
        while alive(pid) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        let killed = !alive(pid);
        if !killed {
            let _ = Command::new("kill").arg(pid.to_string()).status();
        }
        assert!(killed, "the program the shell started was killed with it");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_failure_memory_forgets_the_oldest_past_its_bound() {
        let mut failed = FailedSet::default();
        let job = |index: usize| key(&Location::local(format!("broken-{index}.png")), 1, Size::for_pixels(128), Job::Still(Media::Picture));
        for index in 0..=MAX_FAILED {
            failed.insert(job(index));
        }
        assert!(!failed.contains(&job(0)), "the oldest failure is forgotten first");
        assert!(failed.contains(&job(1)));
        assert!(failed.contains(&job(MAX_FAILED)));

        failed.remove(&job(1));
        assert!(!failed.contains(&job(1)));
        assert_eq!(failed.matching(|key| key.location == Location::local("broken-2.png")), vec![job(2)]);
    }

    /// Ages the file at `path` so it looks `age` old, as a crash orphan or a stale thumbnail would.
    fn aged(path: &Path, age: Duration) {
        let when = std::time::SystemTime::now() - age;
        std::fs::File::options().append(true).open(path).unwrap().set_modified(when).unwrap();
    }

    #[test]
    fn the_sweep_only_takes_temporary_files_past_their_grace() {
        let (root, dir) = folder("sweep");
        std::fs::create_dir_all(&root).unwrap();
        let fresh_temp = root.join("fresh.jpg.1.1.tmp");
        let old_temp = root.join("old.jpg.1.1.tmp");
        let stale = root.join("stale.jpg");
        let fresh = root.join("new.jpg");
        for path in [&fresh_temp, &old_temp, &stale, &fresh] {
            std::fs::write(path, b"x").unwrap();
        }
        aged(&old_temp, TEMP_GRACE + Duration::from_secs(3600));
        aged(&stale, Duration::from_secs((KEEP_DAYS + 1) * 24 * 60 * 60));

        sweep_once(&root, std::time::SystemTime::now());

        assert!(fresh_temp.exists(), "a fresh temporary may still be a concurrent instance's write");
        assert!(!old_temp.exists(), "a temporary past its grace is a crash's");
        assert!(!stale.exists(), "a thumbnail unmade past keeping is stale");
        assert!(fresh.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_config_sweep_only_takes_old_atomic_orphans() {
        assert!(is_atomic_orphan(std::ffi::OsStr::new("settings.yaml.1234.7.tmp")));
        assert!(!is_atomic_orphan(std::ffi::OsStr::new("settings.yaml.tmp")));
        assert!(!is_atomic_orphan(std::ffi::OsStr::new("settings.yaml.x.7.tmp")));
        assert!(!is_atomic_orphan(std::ffi::OsStr::new("settings.yaml.1234.7")));
        assert!(!is_atomic_orphan(std::ffi::OsStr::new("notes.tmp")));

        let (_root, dir) = folder("config-sweep");
        let old_orphan = dir.join("rsimgv.conf.1234.7.tmp");
        let fresh_orphan = dir.join("playlist.xspf.99.3.tmp");
        let old_other_temp = dir.join("notes.tmp");
        let old_unmatched = dir.join("folder_sort.yaml.x.7.tmp");
        for path in [&old_orphan, &fresh_orphan, &old_other_temp, &old_unmatched] {
            std::fs::write(path, b"x").unwrap();
        }
        let week = Duration::from_secs(24 * 60 * 60);
        aged(&old_orphan, ((CONFIG_TEMP_DAYS + 1) as u32) * week);
        aged(&old_other_temp, 30 * week);
        aged(&old_unmatched, 30 * week);

        sweep_config_orphans_once(&dir, std::time::SystemTime::now());

        assert!(!old_orphan.exists(), "an orphan past a week goes");
        assert!(fresh_orphan.exists(), "a fresh orphan may be a live instance's write");
        assert!(old_other_temp.exists(), "a temporary that is not an atomic write's is not ours to take");
        assert!(old_unmatched.exists(), "a name whose pid is not a number is not an atomic write's");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_wanted_that_asks_again_while_being_asked_does_not_panic() {
        // Asking whether the waiters for a thing still want it must not hold the waiters borrowed, or a
        // `wanted` that asks for the same thing again — from a callback that rebuilds its cell, say — panics.
        let thumbnails = Thumbnails::with_root(PathBuf::new());
        let job = key(&Location::local("picture.png"), 1, Size::for_pixels(128), Job::Still(Media::Picture));
        let reentered = Rc::new(Cell::new(false));
        let (again_thumbnails, again_job, flag) = (thumbnails.clone(), job.clone(), reentered.clone());
        let waiter = Waiter {
            wanted: Rc::new(move || {
                if !flag.replace(true) {
                    again_thumbnails.request(again_job.clone(), None, || true, |_| {});
                }
                true
            }),
            urgent: true,
            rank: None,
            on_ready: Box::new(|_| {}),
        };
        thumbnails.inner.waiters.borrow_mut().insert(job.clone(), vec![waiter]);

        glib::MainContext::new()
            .with_thread_default(|| thumbnails.request(job.clone(), None, || true, |_| {}))
            .expect("a fresh main context is not owned");

        // The first waiter, the one it asked for again, and the request that started this: none were dropped.
        assert_eq!(thumbnails.inner.waiters.borrow()[&job].len(), 3);
        assert!(reentered.get());
    }

    #[test]
    fn the_thread_count_is_held_to_what_the_system_has() {
        let thumbnails = Thumbnails::with_root(PathBuf::new());
        thumbnails.set_thread_count(0);
        assert_eq!(thumbnails.inner.max_jobs.get(), 1);
        thumbnails.set_thread_count(usize::MAX);
        assert_eq!(thumbnails.inner.max_jobs.get(), thread_limit());
    }

    #[test]
    fn a_job_slot_is_freed_once_by_its_generation_and_stalled_slots_are_reaped() {
        let start = Instant::now();
        let mut slots = JobSlots::default();
        let still = slots.acquire(false, start);
        let frames = slots.acquire(true, start);
        assert_eq!((slots.len(), slots.frames_len()), (2, 1));

        // Freeing the same generation twice frees once, frame marking included.
        assert!(slots.release(frames));
        assert!(!slots.release(frames));
        assert_eq!((slots.len(), slots.frames_len()), (1, 0));

        // A slot held to the deadline is given up, and a later freeing of it is a no-op.
        assert_eq!(slots.reap(start + JOB_DEADLINE, JOB_DEADLINE), 1);
        assert_eq!(slots.len(), 0);
        assert!(!slots.release(still));
    }

    #[test]
    fn dropping_the_slot_guard_frees_the_slot_it_holds() {
        let thumbnails = Thumbnails::with_root(PathBuf::new());
        let generation = thumbnails.inner.slots.borrow_mut().acquire(false, Instant::now());
        assert_eq!(thumbnails.live_running(), 1);
        drop(JobSlotGuard { thumbnails: thumbnails.clone(), generation });
        assert_eq!(thumbnails.live_running(), 0);
    }

    #[test]
    fn no_more_jobs_run_than_the_thread_count() {
        let (root, dir) = folder("thread-count");
        let context = glib::MainContext::new();
        context
            .with_thread_default(|| {
                let thumbnails = Thumbnails::with_root(root);
                thumbnails.set_thread_count(1);
                for index in 0..3 {
                    thumbnails.request(
                        key(&crate::vfs::Location::local(&dir.join(format!("missing-{index}.png"))), 1, Size::for_pixels(128), Job::Still(Media::Picture)),
                        None,
                        || true,
                        |_| {},
                    );
                    assert_eq!(thumbnails.live_running(), 1);
                }
                let deadline = Instant::now() + Duration::from_secs(5);
                while !thumbnails.inner.waiters.borrow().is_empty() {
                    assert!(Instant::now() < deadline, "the jobs finish");
                    assert!(thumbnails.live_running() <= 1);
                    context.iteration(false);
                }
            })
            .unwrap();
    }

    /// Thumbnails with one file in memory, requested by something on screen while the returned flag says so.
    fn loaded(name: &str) -> (Thumbnails, PathBuf, Rc<Cell<bool>>) {
        let (root, dir) = folder(name);
        let path = picture(&dir, 16, 16);
        let thumbnails = Thumbnails::with_root(root);
        let job = key(&Location::local(&path), 1, Size::for_pixels(128), Job::Still(Media::Picture));
        thumbnails.remember(job.clone(), vec![Pixels::from_file(&Location::local(&path)).expect("read").texture()]);
        let on_screen = Rc::new(Cell::new(true));
        let flag = on_screen.clone();
        // A context of its own, so a job a test leaves behind does not outlive it on the process's context.
        glib::MainContext::new()
            .with_thread_default(|| {
                thumbnails.request(job, None, move || flag.get(), |_| {});
            })
            .expect("a fresh main context is not owned");
        (thumbnails, path, on_screen)
    }

    #[test]
    fn a_thumbnail_is_let_go_once_no_item_shows_it() {
        let (thumbnails, path, on_screen) = loaded("unload");
        thumbnails.unload_offscreen();
        assert!(thumbnails.has_loaded(&Location::local(&path)), "still on screen");

        on_screen.set(false);
        thumbnails.unload_offscreen();
        assert!(!thumbnails.has_loaded(&Location::local(&path)), "no longer on screen");
        assert_eq!(thumbnails.inner.bytes.get(), 0);
        assert!(thumbnails.inner.holders.borrow().is_empty());
    }

    #[test]
    fn clearing_the_memory_lets_go_of_stills_only_when_asked() {
        let (thumbnails, path, _) = loaded("clear-memory");
        assert!(thumbnails.has_loaded(&Location::local(&path)));
        thumbnails.clear_memory_frames();
        assert!(thumbnails.has_loaded(&Location::local(&path)), "clearing frames leaves stills");
        thumbnails.clear_memory_stills();
        assert!(!thumbnails.has_loaded(&Location::local(&path)), "the still is let go");
        assert_eq!(thumbnails.inner.bytes.get(), 0);
    }

    #[test]
    fn asking_again_and_again_keeps_only_the_latest_holders() {
        let (thumbnails, path, _on_screen) = loaded("holders");
        let job = key(&Location::local(&path), 1, Size::for_pixels(128), Job::Still(Media::Picture));
        for _ in 0..3 * MAX_HOLDERS {
            thumbnails.request(job.clone(), None, || true, |_| {});
        }
        assert_eq!(thumbnails.inner.holders.borrow()[&job].len(), MAX_HOLDERS);
    }

    #[test]
    fn with_unloading_off_a_thumbnail_stays_in_memory() {
        let (thumbnails, path, on_screen) = loaded("no-unload");
        thumbnails.inner.unload_offscreen.set(false);
        on_screen.set(false);
        thumbnails.unload_offscreen();
        assert!(thumbnails.has_loaded(&Location::local(&path)));
        assert!(thumbnails.inner.holders.borrow().is_empty(), "what is off screen is still forgotten");
    }

    #[test]
    fn sizes_are_the_next_one_up_from_the_item() {
        assert_eq!(Size::for_pixels(20).pixels(), 32);
        assert_eq!(Size::for_pixels(96).pixels(), 128);
        assert_eq!(Size::for_pixels(128).pixels(), 128);
        assert_eq!(Size::for_pixels(200).pixels(), 256);
        assert_eq!(Size::for_pixels(1500).pixels(), 2048);
        assert_eq!(Size::for_pixels(9000).pixels(), 2048);
    }

    #[test]
    fn a_file_that_is_not_a_picture_makes_no_thumbnail() {
        let (root, dir) = folder("not-picture");
        let path = dir.join("text.png");
        std::fs::write(&path, b"not an image").unwrap();
        assert!(make(Some(&root), &key(&Location::local(&path), 1, Size::for_pixels(128), Job::Still(Media::Picture))).is_none());
    }

    #[test]
    fn a_bigger_cached_still_is_used_for_a_smaller_size() {
        let root = std::env::temp_dir().join(format!("rsimgv-next-thumb-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dir = root.join("256");
        let file = filed(&dir, "abc.jpg");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let pixbuf = gdk_pixbuf::Pixbuf::new(gdk_pixbuf::Colorspace::Rgb, false, 8, 256, 128).unwrap();
        pixbuf.fill(0x80808080);
        let pixels = Pixels::from_pixbuf(&pixbuf);
        let data = pixels.jpeg("file:///clip.mp4", 100, Some(7), None).unwrap();
        write_atomically(&file, &data).unwrap();
        assert!(next_cached_still(&root, "abc", 100, "7", None, Size::for_pixels(128)).is_some(), "the larger still is found");
        assert!(next_cached_still(&root, "abc", 100, "7", None, Size::for_pixels(512)).is_none(), "nothing is larger");
        assert!(next_cached_still(&root, "abc", 101, "7", None, Size::for_pixels(128)).is_none(), "another time is out of date");
        assert!(next_cached_still(&root, "abc", 100, "auto", None, Size::for_pixels(128)).is_none(), "another frame is not used");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_video_gives_a_still_and_a_sequence_of_frames() {
        let (root, dir) = folder("video");
        let Some(path) = video(&dir) else {
            eprintln!("ffmpeg is not installed; skipping");
            return;
        };
        let still = make(Some(&root), &key(&Location::local(&path), 7, Size::for_pixels(128), Job::Still(Media::Video))).expect("still");
        assert_eq!(still.len(), 1);
        let frames = make(Some(&root), &key(&Location::local(&path), 7, Size::for_pixels(128), Job::Frames)).expect("frames");
        // A four-second clip gives one frame a second.
        assert_eq!(frames.len(), 4);
        for frame in &frames {
            assert!(frame.width <= 128 && frame.height <= 128);
        }
    }

    #[test]
    fn one_stream_stopping_does_not_clear_anothers_playing_state() {
        // Two windows' streams, by identity: either playing keeps the set playing, and stopping one leaves the other.
        let mut playing: HashSet<usize> = HashSet::new();
        apply_media_playing(&mut playing, 11, true);
        apply_media_playing(&mut playing, 22, true);
        apply_media_playing(&mut playing, 11, true);
        assert_eq!(playing.len(), 2);
        apply_media_playing(&mut playing, 11, false);
        assert!(playing.contains(&22) && !playing.contains(&11));
        // Stopping a stream that never registered (already released, say) changes nothing.
        apply_media_playing(&mut playing, 33, false);
        assert!(playing.contains(&22));
        apply_media_playing(&mut playing, 22, false);
        assert!(playing.is_empty());
    }

    #[test]
    fn a_cap_is_the_largest_size_at_most_the_setting() {
        assert_eq!(Size::at_most(1).pixels(), 32);
        assert_eq!(Size::at_most(100).pixels(), 64);
        assert_eq!(Size::at_most(256).pixels(), 256);
        assert_eq!(Size::at_most(9000).pixels(), 2048);
        assert_eq!(Size::for_pixels(1500).min(Size::at_most(512)).pixels(), 512, "an item's size is capped");
        assert_eq!(Size::for_pixels(100).min(Size::at_most(512)).pixels(), 128, "a smaller item keeps its size");
    }

    #[test]
    fn the_cache_time_is_read_from_the_jpeg_comment() {
        let (_, dir) = folder("text-chunk");
        let path = picture(&dir, 16, 16);
        let pixbuf = gdk_pixbuf::Pixbuf::from_file(&path).unwrap();
        let pixels = Pixels::from_pixbuf(&pixbuf);
        let data = pixels.jpeg("file:///clip.mp4", 1234, Some(7), None).unwrap();
        assert!(data.starts_with(&[0xff, 0xd8]), "a JPEG");
        assert_eq!(thumb_text(&data, "rsimgv::MTime"), Some("1234"));
        assert_eq!(thumb_text(&data, "rsimgv::Frame"), Some("7"));
        assert_eq!(thumb_text(&data, "rsimgv::Crop"), Some("auto"));
        assert_eq!(thumb_text(&data, "Missing"), None);
        assert_eq!(thumb_text(b"not an image", "rsimgv::MTime"), None);
        assert!(Pixels::decode(&data).is_some(), "the commented JPEG still decodes");
        // A PNG cached by an older rsimgv still reads its tag the same way.
        let png = pixbuf.save_to_bufferv("png", &[("tEXt::rsimgv::MTime", "1234")]).unwrap();
        assert_eq!(thumb_text(&png, "rsimgv::MTime"), Some("1234"));
    }
}
