//! Metadata of pictures and videos: their size, duration, frame rate, codecs and bit rate. `ffprobe` reads each file
//! once on a worker thread, and its answer is kept in a SQLite database in the user's data directory for as long as the
//! file is unchanged. A picture's size still comes from its header when `ffprobe` is not there: that absence is then
//! remembered for the life of the process, so it is not looked for again on every file.

use std::cell::{OnceCell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::hash::{Hash, Hasher};
use std::io::Read;
use std::path::Path;
use std::process::Command;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use gtk::{gdk_pixbuf, gio, glib};
use serde_json::Value;

use super::thumbnail::run_program;
use crate::search::query::Token;
use crate::storage::file_settings::content_hash;
use crate::storage::media_index::MediaIndex;
use crate::storage::metadata_store::{MetadataStore, Stored};
use crate::vfs::{blocking, Location};

/// Files probed at the same time.
const MAX_JOBS: usize = 3;

/// How long one read may run before its slot is freed for others and its copy stopped. `ffprobe` itself is
/// stopped at 30 seconds by the tool timeout; this bounds the rest (copying a file to the cache, hashing),
/// so a few reads stalled on a hung filesystem cannot hold every slot for the life of the process. The slot
/// is freed at the deadline whether the read has ended or not, and the read's own end then frees nothing more.
const JOB_DEADLINE: Duration = Duration::from_secs(120);

/// What a picture or video says about itself, as far as the browse view shows it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MediaMetadata {
    /// The size the picture is shown at: a video's own size stretched by its sample aspect ratio.
    pub width: Option<u32>,
    pub height: Option<u32>,
    /// In seconds.
    pub duration: Option<f64>,
    pub frame_rate: Option<f64>,
    /// The codec of a video, or the format of a picture.
    pub codec: Option<String>,
    pub audio_codec: Option<String>,
    /// In bits per second.
    pub bit_rate: Option<u64>,
}

impl MediaMetadata {
    /// The metadata in `ffprobe`'s JSON output. A `null` probe, from a file it could not read, gives nothing.
    pub fn from_probe(probe: &Value) -> Self {
        let streams = probe["streams"].as_array().map(Vec::as_slice).unwrap_or_default();
        // A cover picture on an audio file is a stream too, but it is not the video.
        let video = streams
            .iter()
            .find(|stream| stream["codec_type"] == "video" && stream["disposition"]["attached_pic"].as_i64() != Some(1));
        let audio = streams.iter().find(|stream| stream["codec_type"] == "audio");
        let format = &probe["format"];
        Self {
            width: video.and_then(|stream| stream["width"].as_u64().map(|width| display_width(width, &stream["sample_aspect_ratio"]))),
            // A probe is file-controlled input: a size past `u32::MAX` saturates instead of wrapping to a small one.
            height: video.and_then(|stream| stream["height"].as_u64()).map(u32_saturating_from_u64),
            duration: number(&format["duration"])
                .or_else(|| video.and_then(|stream| number(&stream["duration"])))
                .filter(|seconds| *seconds > 0.0),
            frame_rate: video.and_then(|stream| rational(&stream["avg_frame_rate"])),
            codec: video.and_then(|stream| stream["codec_name"].as_str()).map(str::to_owned),
            audio_codec: audio.and_then(|stream| stream["codec_name"].as_str()).map(str::to_owned),
            // The video's own rate, which is what a video is encoded at, and the container's total if it has none.
            bit_rate: video
                .and_then(|stream| number(&stream["bit_rate"]))
                .or_else(|| number(&format["bit_rate"]))
                .map(u64_saturating_from_f64),
        }
    }
}

/// A frame rate as text, to two decimal places at most, without trailing zeros: `30fps`, `29.97fps`.
pub fn format_fps(fps: f64) -> String {
    let text = format!("{fps:.2}");
    format!("{}fps", text.trim_end_matches('0').trim_end_matches('.'))
}

/// A number ffprobe wrote, which it writes as a string.
fn number(value: &Value) -> Option<f64> {
    value.as_str().and_then(|text| text.parse().ok()).or_else(|| value.as_f64())
}

/// A `u64` a probe reported as a `u32` size, saturating at `u32::MAX` instead of wrapping.
fn u32_saturating_from_u64(value: u64) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

/// A probe's bit rate as a `u64`, saturating: a missing, negative or non-finite rate counts as none (0),
/// and one past `u64::MAX` as the maximum.
fn u64_saturating_from_f64(value: f64) -> u64 {
    if value.is_nan() || value <= 0.0 {
        0
    } else if value >= u64::MAX as f64 {
        u64::MAX
    } else {
        value as u64
    }
}

/// A frame rate such as `30000/1001`, as frames a second. `0/0` means unknown.
/// The width a picture `width` pixels wide is shown at, given its sample aspect ratio as `ffprobe` writes it (`4:3`). A
/// ratio that is missing, unknown (`N/A`, `0:1`) or square leaves the width as it is.
fn display_width(width: u64, sample_aspect_ratio: &Value) -> u32 {
    let ratio = sample_aspect_ratio.as_str().and_then(|text| text.split_once(':'));
    match ratio.and_then(|(numerator, denominator)| Some((numerator.parse::<f64>().ok()?, denominator.parse::<f64>().ok()?))) {
        // The clamp keeps the float-to-int cast below from ever being the thing that decides the value:
        // an infinite ratio saturates at `u32::MAX` here instead of relying on the cast's own saturation.
        Some((numerator, denominator)) if numerator > 0.0 && denominator > 0.0 => {
            (width as f64 * numerator / denominator).round().clamp(0.0, f64::from(u32::MAX)) as u32
        }
        _ => u32_saturating_from_u64(width),
    }
}

fn rational(value: &Value) -> Option<f64> {
    let (numerator, denominator) = value.as_str()?.split_once('/')?;
    let (numerator, denominator): (f64, f64) = (numerator.parse().ok()?, denominator.parse().ok()?);
    (numerator > 0.0 && denominator > 0.0).then(|| numerator / denominator)
}

/// A file's metadata as last read, with the modification time and size it was read at.
#[derive(Clone)]
struct Known {
    mtime: i64,
    size: u64,
    metadata: MediaMetadata,
}

/// How many files' metadata is kept in memory. Past this the memory is cleared, and the files are read again when asked.
const MAX_KNOWN: usize = 20_000;

/// A file to probe: its location, modification time in seconds, and size in bytes.
type Key = (Location, i64, u64);

/// A request for a file's metadata. `wanted` says whether it is still needed.
struct Waiter {
    wanted: Rc<dyn Fn() -> bool>,
    on_ready: Box<dyn FnOnce()>,
}

/// The slots of the reads running now, each stamped with the generation that took it and when. A slot is
/// freed by its generation, so a read that ends twice, outlives its deadline, or is abandoned with its future
/// cannot free another read's slot or hold its own past the deadline.
#[derive(Default)]
struct Slots {
    starts: HashMap<u64, Instant>,
    next: u64,
}

impl Slots {
    /// Takes a slot, giving back the generation that owns it.
    fn acquire(&mut self, now: Instant) -> u64 {
        self.next += 1;
        self.starts.insert(self.next, now);
        self.next
    }

    /// Frees the slot `generation` owns. Whether it was still held.
    fn release(&mut self, generation: u64) -> bool {
        self.starts.remove(&generation).is_some()
    }

    /// Frees every slot held at least `deadline` ago. How many were freed.
    fn reap(&mut self, now: Instant, deadline: Duration) -> usize {
        let before = self.starts.len();
        self.starts.retain(|_, started| now.duration_since(*started) < deadline);
        before - self.starts.len()
    }

    fn len(&self) -> usize {
        self.starts.len()
    }
}

/// Frees its slot on drop — including a future abandoned or unwinding from a panic — so `running` can never
/// be left counting a read that is not there any more. Releasing a slot `finish` or the deadline already
/// freed is a no-op in the generations map, never a second freeing.
struct SlotGuard {
    info: MediaInfo,
    generation: u64,
}

impl Drop for SlotGuard {
    fn drop(&mut self) {
        if let Ok(mut slots) = self.info.inner.slots.try_borrow_mut() {
            slots.release(self.generation);
        }
    }
}

struct Inner {
    /// The shared database, taken the first time it opens successfully. A failed open is not kept here, so
    /// metadata is read but not kept between runs until the shared open succeeds on a later ask.
    store: OnceCell<Rc<dyn MetadataStore>>,
    known: RefCell<HashMap<Location, Known>>,
    waiters: RefCell<HashMap<Key, Vec<Waiter>>>,
    queue: RefCell<VecDeque<Key>>,
    slots: RefCell<Slots>,
}

thread_local! {
    static SHARED: MediaInfo = MediaInfo::new();
}

/// The metadata of the files of the app: one per process, like the thumbnails.
#[derive(Clone)]
pub struct MediaInfo {
    inner: Rc<Inner>,
}

impl MediaInfo {
    /// The metadata of this app, in one database in the user's data directory.
    pub fn shared() -> Self {
        SHARED.with(Self::clone)
    }

    fn new() -> Self {
        Self {
            inner: Rc::new(Inner {
                store: OnceCell::new(),
                known: RefCell::default(),
                waiters: RefCell::default(),
                queue: RefCell::default(),
                slots: RefCell::default(),
            }),
        }
    }

    /// The database metadata is kept in: the one shared connection (see `media_index::shared`). While it cannot
    /// be opened, metadata is read without being kept; the failure is reported (and throttled) there, and the
    /// next ask tries again rather than giving up for the life of this thread's `MediaInfo`.
    fn store(&self) -> Rc<dyn MetadataStore> {
        if let Some(store) = self.inner.store.get() {
            return store.clone();
        }
        match crate::storage::media_index::shared() {
            Some(index) => self.inner.store.get_or_init(|| Rc::new(SharedStore { index }) as Rc<dyn MetadataStore>).clone(),
            None => Rc::new(NoStore),
        }
    }

    /// The metadata of the file at `path`, if it is known for this modification time and size: from memory, or else from
    /// the store. Nothing is read here; a caller that gets nothing queues a read with `request`.
    pub fn get(&self, path: &Location, mtime: i64, size: u64) -> Option<MediaMetadata> {
        {
            let known = self.inner.known.borrow();
            if let Some(known) = known.get(path).filter(|known| known.mtime == mtime && known.size == size) {
                return Some(known.metadata.clone());
            }
        }
        let stored = self.store().lookup(path, mtime, size)?;
        self.remember(path.clone(), mtime, size, stored.metadata.clone());
        Some(stored.metadata)
    }

    /// Keeps the metadata of a file in memory, clearing what is kept first if it is full.
    fn remember(&self, path: Location, mtime: i64, size: u64, metadata: MediaMetadata) {
        let mut known = self.inner.known.borrow_mut();
        if known.len() >= MAX_KNOWN {
            known.clear();
        }
        known.insert(path, Known { mtime, size, metadata });
    }

    /// The metadata of the file at `path`, if it is known now. Otherwise it is read in the background, and
    /// `on_ready` is called once it is, as long as `wanted` still says it is needed.
    pub fn request(
        &self,
        path: &Location,
        mtime: i64,
        size: u64,
        wanted: impl Fn() -> bool + 'static,
        on_ready: impl FnOnce() + 'static,
    ) -> Option<MediaMetadata> {
        if let Some(metadata) = self.get(path, mtime, size) {
            return Some(metadata);
        }
        let key: Key = (path.clone(), mtime, size);
        crate::debug_log!("playlist-debug: metadata request {} queued={} running={}", anonymous(path), self.inner.queue.borrow().len(), self.inner.slots.borrow().len());
        let waiter = Waiter {
            wanted: Rc::new(wanted),
            on_ready: Box::new(on_ready),
        };
        // Already being read: this request is told too when it is. Requests that no longer want the file are
        // dropped first, so the list does not grow each time a cell asks again. Whether they still want it is
        // asked with no borrow held, so a `wanted` that asks for metadata again cannot panic on the borrow.
        let existing = self
            .inner
            .waiters
            .borrow()
            .get(&key)
            .map(|list| list.iter().map(|waiter| waiter.wanted.clone()).collect::<Vec<_>>());
        if let Some(wanteds) = existing {
            let mut kept = wanteds.iter().map(|wanted| wanted()).collect::<Vec<_>>().into_iter();
            let mut waiters = self.inner.waiters.borrow_mut();
            match waiters.get_mut(&key) {
                Some(list) => {
                    list.retain(|_| kept.next().unwrap_or(true));
                    list.push(waiter);
                }
                // It finished while `wanted` was being asked, so this is a new request for it.
                None => {
                    waiters.insert(key.clone(), vec![waiter]);
                }
            }
            drop(waiters);
            // Asked for again while queued, so it is wanted now: it moves to the front of the queue.
            self.prioritise(path, mtime, size);
            return None;
        }
        self.inner.waiters.borrow_mut().insert(key.clone(), vec![waiter]);
        self.inner.queue.borrow_mut().push_back(key);
        self.start_jobs();
        None
    }

    /// Whether a request for the metadata of the file at `path` is still waiting for it.
    pub fn is_pending(&self, path: &Location, mtime: i64, size: u64) -> bool {
        self.inner.waiters.borrow().contains_key(&(path.clone(), mtime, size))
    }

    /// Moves the file at `path` to the front of the queue, where the next read is taken from, if it is queued.
    pub fn prioritise(&self, path: &Location, mtime: i64, size: u64) {
        let key: Key = (path.clone(), mtime, size);
        let mut queue = self.inner.queue.borrow_mut();
        if let Some(position) = queue.iter().position(|queued| queued == &key) {
            queue.remove(position);
            queue.push_back(key);
        }
    }

    /// Starts queued files while there is room for them. Slots whose reads have outlived the deadline are
    /// freed first, so stalled reads cannot keep the slots from newer work.
    fn start_jobs(&self) {
        self.inner.slots.borrow_mut().reap(Instant::now(), JOB_DEADLINE);
        while self.inner.slots.borrow().len() < MAX_JOBS {
            let Some(key) = self.next_wanted() else { return };
            let generation = self.inner.slots.borrow_mut().acquire(Instant::now());
            let guard = SlotGuard { info: self.clone(), generation };
            glib::spawn_future_local(run(self.clone(), key, guard));
        }
    }

    /// Frees the slot `generation` owns, where it still holds it.
    fn release_slot(&self, generation: u64) {
        self.inner.slots.borrow_mut().release(generation);
    }

    /// The newest queued file that something on screen still wants. A file nothing wants any more is dropped.
    fn next_wanted(&self) -> Option<Key> {
        loop {
            let key = self.inner.queue.borrow_mut().pop_back()?;
            // Asked with no borrow held, so a `wanted` that asks for metadata again (re-entering `request`)
            // does not panic on a borrow already out.
            let wanteds = self
                .inner
                .waiters
                .borrow()
                .get(&key)
                .map(|list| list.iter().map(|waiter| waiter.wanted.clone()).collect::<Vec<_>>());
            let wanted = wanteds.as_ref().is_some_and(|list| list.iter().any(|wanted| wanted()));
            if wanted {
                return Some(key);
            }
            self.inner.waiters.borrow_mut().remove(&key);
        }
    }

    /// Keeps what was read and calls the requests that still want it.
    fn finish(&self, generation: u64, key: Key, stored: Stored, persist: bool) {
        self.release_slot(generation);
        let (path, mtime, size) = key.clone();
        crate::debug_log!("playlist-debug: metadata finish {}", anonymous(&path));
        if persist {
            if let Err(err) = self.store().record(&path, mtime, size, &stored) {
                eprintln!("rsimgv: could not save the metadata of {}: {err}", anonymous(&path));
            }
        }
        self.remember(path, mtime, size, stored.metadata);
        let waiters = self.inner.waiters.borrow_mut().remove(&key).unwrap_or_default();
        for waiter in waiters {
            if (waiter.wanted)() {
                (waiter.on_ready)();
            }
        }
        self.start_jobs();
    }
}

/// A stand-in for a file's name in logs: a hash of the path, with the extension kept.
pub fn anonymous(path: &Location) -> String {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    path.hash(&mut hasher);
    match path.extension() {
        Some(extension) => format!("{:016x}.{extension}", hasher.finish()),
        None => format!("{:016x}", hasher.finish()),
    }
}

/// Reads one file on a worker thread, then keeps the result on the main loop and saves it to the store. The caller has
/// already looked the file up in the store and found nothing current, so it is read. `guard` holds the read's
/// slot until it ends, however it ends; the watchdog cancels the copy being made at the deadline where the slot
/// is freed, so a stalled read is both stopped where it can be and disowned where it cannot.
async fn run(info: MediaInfo, key: Key, guard: SlotGuard) {
    use gtk::gio::prelude::CancellableExt as _;

    let generation = guard.generation;
    let keeps_hash = info.store().keeps_hash();
    let cancel = gio::Cancellable::new();
    let watchdog = {
        let cancel = cancel.clone();
        glib::timeout_add_local_once(JOB_DEADLINE, move || cancel.cancel())
    };
    let work = key.clone();
    let probed = gio::spawn_blocking(move || read(&work, keeps_hash, &cancel)).await.ok().flatten();
    watchdog.remove();
    match probed {
        Some(stored) => info.finish(generation, key, stored, true),
        // `ffprobe` stalled on the file, so nothing is saved and the next run asks again. With no `ffprobe`
        // at all, `read` still gives back what the header says, and that is saved like any other answer.
        None => info.finish(generation, key, Stored::default(), false),
    }
    // The slot was freed by `finish` (or by the deadline); the guard's own freeing is then a no-op.
    drop(guard);
}

/// The metadata of the file in `key`, read with `ffprobe`, with its content hash if `keeps_hash`. `None` only when
/// `ffprobe` stalls on the file; when there is no `ffprobe` to run, the probe is empty and a picture's size still
/// comes from its header. The copy to the cache stops when `cancel` is cancelled; the hash that follows reads
/// bounded samples, so it needs no token of its own.
fn read(key: &Key, keeps_hash: bool, cancel: &gio::Cancellable) -> Option<Stored> {
    let location = &key.0;
    // `ffprobe` needs a path, so a file without one is copied to the cache.
    let path = blocking::local_copy_cancellable(location, cancel).ok()?;
    let probe = run_ffprobe(&path).ok()?.unwrap_or(Value::Null);
    let mut metadata = MediaMetadata::from_probe(&probe);
    size_from_header(&mut metadata, &path);
    let hash = if keeps_hash { content_hash(location).ok() } else { None };
    let file_type = mime_type(&path);
    Some(Stored { metadata, hash, file_type: Some(file_type), probe: Some(probe) })
}

/// The MIME type of the file at `path`. It is guessed from the file name, which is instant and reads nothing. Only when
/// the name does not say what the file is is its start read, to tell from its content.
fn mime_type(path: &Path) -> String {
    let (content_type, uncertain) = gio::content_type_guess(Some(path), None::<&[u8]>);
    let content_type = if uncertain { sniff(path).unwrap_or(content_type) } else { content_type };
    gio::content_type_get_mime_type(&content_type).map_or_else(|| content_type.to_string(), |mime| mime.to_string())
}

/// The content type of the first bytes of the file at `path`, for a file whose name does not tell what it is.
fn sniff(path: &Path) -> Option<glib::GString> {
    let mut header = [0; 512];
    let count = std::fs::File::open(path).and_then(|mut file| file.read(&mut header)).ok()?;
    Some(gio::content_type_guess(Some(path), Some(&header[..count])).0)
}

/// Fills in a picture's size from its header, for when `ffprobe` gave none.
fn size_from_header(metadata: &mut MediaMetadata, path: &Path) {
    if metadata.width.is_none() {
        if let Some((_, width, height)) = gdk_pixbuf::Pixbuf::file_info(path) {
            metadata.width = Some(width as u32);
            metadata.height = Some(height as u32);
        }
    }
}

/// The shared media index as a [`MetadataStore`]: every operation takes the one connection's lock and passes
/// the call on, so metadata shares the database (and its single connection) with the other stores.
struct SharedStore {
    index: Arc<Mutex<MediaIndex>>,
}

impl SharedStore {
    fn lock(&self) -> MutexGuard<'_, MediaIndex> {
        self.index.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl MetadataStore for SharedStore {
    fn lookup(&self, path: &Location, mtime: i64, size: u64) -> Option<Stored> {
        // The index's own lookup forgets a stale row through the index itself, so no second lock is taken here.
        self.lock().lookup(path, mtime, size)
    }

    fn record(&self, path: &Location, mtime: i64, size: u64, stored: &Stored) -> std::io::Result<()> {
        self.lock().record(path, mtime, size, stored)
    }

    fn forget(&self, path: &Location) -> std::io::Result<()> {
        self.lock().forget(path)
    }

    fn keeps_hash(&self) -> bool {
        self.lock().keeps_hash()
    }

    fn search(&self, tokens: &[Token]) -> Option<Vec<Location>> {
        self.lock().search(tokens)
    }
}

/// A store for when the database cannot be opened: it keeps nothing, so metadata is read again when it is needed.
struct NoStore;

impl MetadataStore for NoStore {
    fn lookup(&self, _path: &Location, _mtime: i64, _size: u64) -> Option<Stored> {
        None
    }

    fn record(&self, _path: &Location, _mtime: i64, _size: u64, _stored: &Stored) -> std::io::Result<()> {
        Ok(())
    }

    fn forget(&self, _path: &Location) -> std::io::Result<()> {
        Ok(())
    }

    fn keeps_hash(&self) -> bool {
        false
    }
}

/// The tags `ffprobe` is asked for, on each stream: where a video was taken and when it was made. Tag names are matched
/// exactly, so each spelling a file might use is listed. The tags of pictures are not in `ffprobe`'s output, so they
/// are read elsewhere.
const PROBE_TAGS: &str = "location,location-eng,com.apple.quicktime.location.ISO6709,creation_time,date";

/// Whether `ffprobe` has been looked for and not found. Looked for once per process: a running system does not gain
/// an `ffprobe` mid-run, and asking on every file would spawn a program that is not there each time.
static FFPROBE_ABSENT: AtomicBool = AtomicBool::new(false);

/// `ffprobe`'s answer for the file at `path`: its JSON, or `None` if it could not read the file or is not there at
/// all. An error is returned only when `ffprobe` stalls on the file.
fn run_ffprobe(path: &Path) -> std::io::Result<Option<Value>> {
    probe_with("ffprobe", path, true)
}

/// Runs `program` as a probe of `path`. A program that cannot be started because there is none (`NotFound`) is an
/// empty probe, not an error — the caller carries on with it, so a picture's size comes from its header — and when
/// `remember_absent` that absence is remembered for the life of the process (see `FFPROBE_ABSENT`).
fn probe_with(program: &str, path: &Path, remember_absent: bool) -> std::io::Result<Option<Value>> {
    if remember_absent && FFPROBE_ABSENT.load(Ordering::Relaxed) {
        return Ok(None);
    }
    let entries = format!(
        "format=duration,bit_rate:\
         stream=codec_type,codec_name,width,height,sample_aspect_ratio,avg_frame_rate,duration,bit_rate:stream_tags={PROBE_TAGS}:\
         stream_disposition=attached_pic"
    );
    match run_program(
        Command::new(program)
            .args(["-v", "error", "-print_format", "json", "-show_entries"])
            .arg(entries)
            .arg(path),
    ) {
        Ok(output) => Ok(output.and_then(|output| serde_json::from_slice(&output).ok())),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            if remember_absent {
                FFPROBE_ABSENT.store(true, Ordering::Relaxed);
            }
            Ok(None)
        }
        Err(err) => Err(err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_video_s_probe_gives_its_size_length_rate_and_audio() {
        let probe = json!({
            "streams": [
                {"codec_type": "video", "codec_name": "h264", "width": 1920, "height": 1080,
                 "avg_frame_rate": "30000/1001", "disposition": {"attached_pic": 0}},
                {"codec_type": "audio", "codec_name": "aac"}
            ],
            "format": {"duration": "12.500000", "bit_rate": "2500000"}
        });
        let metadata = MediaMetadata::from_probe(&probe);
        assert_eq!(metadata.width, Some(1920));
        assert_eq!(metadata.height, Some(1080));
        assert_eq!(metadata.duration, Some(12.5));
        assert!((metadata.frame_rate.unwrap() - 29.97).abs() < 0.01);
        assert_eq!(metadata.codec.as_deref(), Some("h264"));
        assert_eq!(metadata.audio_codec.as_deref(), Some("aac"));
        assert_eq!(metadata.bit_rate, Some(2_500_000));
    }

    #[test]
    fn a_video_with_non_square_pixels_has_the_size_it_is_shown_at() {
        let sized = |ratio: &str| {
            let probe = json!({"streams": [{"codec_type": "video", "width": 640, "height": 480, "sample_aspect_ratio": ratio}]});
            MediaMetadata::from_probe(&probe).width
        };
        assert_eq!(sized("4:3"), Some(853));
        assert_eq!(sized("1:1"), Some(640));
        assert_eq!(sized("0:1"), Some(640));
        assert_eq!(sized("N/A"), Some(640));
    }

    #[test]
    fn a_picture_has_a_format_and_no_length_or_rate() {
        let probe = json!({
            "streams": [{"codec_type": "video", "codec_name": "png", "width": 640, "height": 480,
                         "avg_frame_rate": "0/0", "disposition": {"attached_pic": 0}}],
            "format": {"duration": "N/A"}
        });
        let metadata = MediaMetadata::from_probe(&probe);
        assert_eq!((metadata.width, metadata.height), (Some(640), Some(480)));
        assert_eq!(metadata.codec.as_deref(), Some("png"));
        assert_eq!(metadata.duration, None);
        assert_eq!(metadata.frame_rate, None);
    }

    #[test]
    fn a_cover_picture_is_not_the_video() {
        let probe = json!({
            "streams": [
                {"codec_type": "video", "codec_name": "mjpeg", "width": 300, "height": 300,
                 "disposition": {"attached_pic": 1}},
                {"codec_type": "audio", "codec_name": "mp3"}
            ],
            "format": {"duration": "180.0"}
        });
        let metadata = MediaMetadata::from_probe(&probe);
        assert_eq!(metadata.codec, None);
        assert_eq!(metadata.width, None);
        assert_eq!(metadata.audio_codec.as_deref(), Some("mp3"));
    }

    #[test]
    fn frame_rates_show_two_decimals_at_most() {
        assert_eq!(format_fps(30.0), "30fps");
        assert_eq!(format_fps(30000.0 / 1001.0), "29.97fps");
        assert_eq!(format_fps(25.5), "25.5fps");
    }

    #[test]
    fn no_probe_gives_nothing() {
        assert_eq!(MediaMetadata::from_probe(&Value::Null), MediaMetadata::default());
    }

    #[test]
    fn sizes_and_rates_past_their_types_saturate_instead_of_wrapping() {
        // A probe is file-controlled input: dimensions and rates past the stored types pin at the maximum
        // rather than wrapping to a small, plausible-looking value.
        let probe = json!({
            "streams": [{"codec_type": "video", "width": u64::MAX, "height": u64::from(u32::MAX) + 1, "bit_rate": "1e30"}],
            "format": {}
        });
        let metadata = MediaMetadata::from_probe(&probe);
        assert_eq!(metadata.width, Some(u32::MAX));
        assert_eq!(metadata.height, Some(u32::MAX));
        assert_eq!(metadata.bit_rate, Some(u64::MAX));
        assert_eq!(u64_saturating_from_f64(-5.0), 0);
        assert_eq!(u64_saturating_from_f64(f64::NAN), 0);
    }

    #[test]
    fn a_slot_is_freed_once_by_its_generation_and_stalled_slots_are_reaped() {
        let start = Instant::now();
        let mut slots = Slots::default();
        let first = slots.acquire(start);
        let second = slots.acquire(start);
        assert_eq!(slots.len(), 2);

        // Freeing the same generation twice frees once, and never another read's slot.
        assert!(slots.release(first));
        assert!(!slots.release(first));
        assert_eq!(slots.len(), 1);

        // A slot held to the deadline is given up, so its read cannot hold the slot for good.
        assert_eq!(slots.reap(start + JOB_DEADLINE, JOB_DEADLINE), 1);
        assert_eq!(slots.len(), 0);
        assert!(!slots.release(second), "already freed by the deadline");
    }

    #[test]
    fn dropping_the_guard_frees_the_slot_it_holds() {
        let info = MediaInfo::new();
        let generation = info.inner.slots.borrow_mut().acquire(Instant::now());
        assert_eq!(info.inner.slots.borrow().len(), 1);
        drop(SlotGuard { info: info.clone(), generation });
        assert_eq!(info.inner.slots.borrow().len(), 0);
    }

    #[test]
    fn without_a_probe_program_a_pictures_size_comes_from_its_header() {
        // A program that is not there stands in for a system with no `ffprobe` (the same trick the thumbnail
        // tests use for a missing program), without disturbing `PATH` for tests running alongside this one.
        let dir = std::env::temp_dir().join(format!("rsimgv-metadata-no-probe-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("picture.png");
        let pixbuf = gdk_pixbuf::Pixbuf::new(gdk_pixbuf::Colorspace::Rgb, false, 8, 640, 480).unwrap();
        pixbuf.fill(0x3366ccff);
        pixbuf.savev(&path, "png", &[]).unwrap();

        // No program to run: an empty probe, not an error, so `read` carries on to the header.
        let probe = probe_with("rsimgv-no-such-probe-program", &path, false).unwrap().unwrap_or(Value::Null);
        let mut metadata = MediaMetadata::from_probe(&probe);
        size_from_header(&mut metadata, &path);
        assert_eq!((metadata.width, metadata.height), (Some(640), Some(480)));

        // And when the absence is remembered, the flag is set and the program is not looked for again.
        probe_with("rsimgv-no-such-probe-program", &path, true).unwrap();
        assert!(FFPROBE_ABSENT.load(Ordering::Relaxed));
        // Leave the process as it was found, for any other test that probes for real.
        FFPROBE_ABSENT.store(false, Ordering::Relaxed);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
