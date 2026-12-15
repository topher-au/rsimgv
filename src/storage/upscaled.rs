//! Upscaled copies of pictures, kept in the app's data directory instead of beside the originals. A copy is named by
//! a hash of the original's content, so it is still found after the original is moved or renamed, and an edited
//! original, whose content differs, does not show a stale copy. Pure: no GTK.

use std::collections::{HashMap, VecDeque};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::UNIX_EPOCH;

use xxhash_rust::xxh3::Xxh3;

use crate::vfs::{blocking, Cancel, Location};

/// A file's hash, with the size and modification time it was made at, so it is made again only when they change.
type Remembered = (u64, u128, String);

/// The folder the copies are in: `upscaled` in the user's data directory, or in `RSIMGV_DATA` when it is set.
pub fn folder() -> PathBuf {
    let root = std::env::var_os("RSIMGV_DATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| glib::user_data_dir().join("rsimgv"));
    root.join("upscaled")
}

/// Where the upscaled copy of `original` is, or would be: a PNG, named by the hash of the original's content. The
/// original must be readable.
pub fn path_for(original: &Location) -> std::io::Result<PathBuf> {
    path_in(&folder(), original)
}

/// The upscaled copy of `original`, if one has been made.
pub fn find(original: &Location) -> Option<PathBuf> {
    path_for(original).ok().filter(|copy| copy.is_file())
}

/// The upscaled copy of `original`, if one has been made, hashing it on the calling thread unless `cancel` stops it
/// between chunks. For a worker thread: hashing a whole picture must not hold up the thread that asks.
pub fn find_cancellable(original: &Location, cancel: &Cancel) -> Option<PathBuf> {
    path_for_cancellable(original, cancel).ok().filter(|copy| copy.is_file())
}

/// Where the upscaled copy of `original` is, or would be, as `path_for`, but stopping the hash when `cancel` is cancelled.
pub fn path_for_cancellable(original: &Location, cancel: &Cancel) -> std::io::Result<PathBuf> {
    path_in_cancellable(&folder(), original, cancel)
}

/// The upscaled copy of `original`, if one has been made and its hash is already remembered for the size and
/// modification time it has now. Nothing is hashed: this is the cheap question ("is there a copy to switch to?")
/// a caller on the main thread may ask before deciding whether switching is worth a worker thread's hash.
pub fn find_cached(original: &Location) -> Option<PathBuf> {
    let (size, modified) = size_and_modified(original).ok()?;
    let key = keys().lock().unwrap_or_else(|poisoned| poisoned.into_inner()).remembered(original, size, modified)?;
    Some(folder().join(format!("{key}.png"))).filter(|copy| copy.is_file())
}

fn path_in(folder: &Path, original: &Location) -> std::io::Result<PathBuf> {
    path_in_cancellable(folder, original, &Cancel::new())
}

fn path_in_cancellable(folder: &Path, original: &Location, cancel: &Cancel) -> std::io::Result<PathBuf> {
    Ok(folder.join(format!("{}.png", content_key_cancellable(original, cancel)?)))
}

/// The size of the file at `location` and when it was last modified, in nanoseconds since the epoch.
fn size_and_modified(location: &Location) -> std::io::Result<(u64, u128)> {
    match location.as_local_path() {
        Some(path) => {
            let metadata = std::fs::metadata(path)?;
            let modified = metadata.modified()?.duration_since(UNIX_EPOCH).map_err(std::io::Error::other)?;
            Ok((metadata.len(), modified.as_nanos()))
        }
        None => {
            let metadata = blocking::stat(location).map_err(std::io::Error::other)?;
            Ok((metadata.size, metadata.modified.unwrap_or_default().max(0) as u128 * 1_000_000_000))
        }
    }
}

/// How many files' hashes are remembered. Past this the least recently used go, so a long run over many
/// folders cannot grow the memory without bound; a forgotten hash is simply hashed again when next wanted.
const MAX_KEYS: usize = 512;

/// The remembered hashes, bounded: `order` holds each location least recently used first, so forgetting the
/// oldest is a pop from the front.
#[derive(Default)]
struct Keys {
    known: HashMap<Location, Remembered>,
    order: VecDeque<Location>,
    cap: usize,
}

impl Keys {
    fn with_cap(cap: usize) -> Self {
        Self { known: HashMap::new(), order: VecDeque::new(), cap }
    }

    /// The hash remembered for `location` at this size and modification time, marked now the most recently used,
    /// or `None` where it is not remembered or the file has changed since.
    fn remembered(&mut self, location: &Location, size: u64, modified: u128) -> Option<String> {
        let (known_size, known_modified, key) = self.known.get(location)?;
        if *known_size != size || *known_modified != modified {
            return None;
        }
        let key = key.clone();
        if let Some(position) = self.order.iter().position(|known| known == location) {
            let _ = self.order.remove(position);
        }
        self.order.push_back(location.clone());
        Some(key)
    }

    /// Remembers `key` for `location` as the most recently used, forgetting the oldest past the cap.
    fn remember(&mut self, location: Location, remembered: Remembered) {
        let fresh = !self.known.contains_key(&location);
        self.known.insert(location.clone(), remembered);
        if fresh {
            self.order.push_back(location);
        } else if let Some(position) = self.order.iter().position(|known| known == &location) {
            let _ = self.order.remove(position);
            self.order.push_back(location);
        }
        let cap = if self.cap == 0 { MAX_KEYS } else { self.cap };
        while self.known.len() > cap {
            let Some(oldest) = self.order.pop_front() else { break };
            self.known.remove(&oldest);
        }
    }
}

fn keys() -> &'static Mutex<Keys> {
    static KEYS: OnceLock<Mutex<Keys>> = OnceLock::new();
    KEYS.get_or_init(|| Mutex::new(Keys::with_cap(MAX_KEYS)))
}

/// The hash of the content of the file at `location`, as 32 lowercase hex digits. The whole-file hash stops
/// between chunks when `cancel` is cancelled, with an `Interrupted` error: a caller that has moved on need
/// not pay for hashing a large picture to the end.
fn content_key_cancellable(location: &Location, cancel: &Cancel) -> std::io::Result<String> {
    use gtk::gio::prelude::CancellableExt as _;

    let (size, modified) = size_and_modified(location)?;
    if let Some(key) = keys().lock().unwrap_or_else(|poisoned| poisoned.into_inner()).remembered(location, size, modified) {
        return Ok(key);
    }

    let mut file = blocking::open(location).map_err(std::io::Error::other)?;
    let mut hasher = Xxh3::new();
    let mut buffer = vec![0; 256 * 1024];
    loop {
        if cancel.is_cancelled() {
            return Err(std::io::Error::new(std::io::ErrorKind::Interrupted, "hashing cancelled"));
        }
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    let key = format!("{:032x}", hasher.digest128());
    keys()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .remember(location.clone(), (size, modified, key.clone()));
    Ok(key)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rsimgv-upscaled-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("scratch folder");
        dir
    }

    #[test]
    fn a_copy_follows_the_content_not_the_name() {
        let dir = scratch("content");
        let (first, second, other) = (dir.join("first.jpg"), dir.join("second.jpg"), dir.join("other.jpg"));
        std::fs::write(&first, b"same pixels").unwrap();
        std::fs::write(&second, b"same pixels").unwrap();
        std::fs::write(&other, b"other pixels").unwrap();
        let store = dir.join("store");

        let copy = path_in(&store, &Location::local(&first)).unwrap();
        assert_eq!(copy, path_in(&store, &Location::local(&second)).unwrap(), "a renamed original finds the same copy");
        assert_ne!(copy, path_in(&store, &Location::local(&other)).unwrap(), "different content has its own copy");
        assert_eq!(copy.extension().and_then(|extension| extension.to_str()), Some("png"));
    }

    #[test]
    fn an_edited_original_does_not_find_the_old_copy() {
        let dir = scratch("edited");
        let original = dir.join("photo.jpg");
        std::fs::write(&original, b"before").unwrap();
        let before = path_in(&dir, &Location::local(&original)).unwrap();
        // A different length, so the remembered hash is not reused even where the modification time is coarse.
        std::fs::write(&original, b"after the edit").unwrap();
        assert_ne!(before, path_in(&dir, &Location::local(&original)).unwrap());
    }

    #[test]
    fn a_missing_original_has_no_copy() {
        assert!(path_in(&scratch("missing"), &Location::local("/nonexistent/picture.jpg")).is_err());
    }

    #[test]
    fn the_remembered_hashes_are_bounded_least_recently_used_first() {
        let mut keys = Keys::with_cap(2);
        let remembered = |key: &str| (1, 2, key.to_owned());
        let (first, second, third) = (
            Location::local("/a.jpg"),
            Location::local("/b.jpg"),
            Location::local("/c.jpg"),
        );
        keys.remember(first.clone(), remembered("a"));
        keys.remember(second.clone(), remembered("b"));
        // Using the first again makes it the most recently used, so the second is the oldest.
        assert_eq!(keys.remembered(&first, 1, 2).as_deref(), Some("a"));
        keys.remember(third.clone(), remembered("c"));
        assert_eq!(keys.known.len(), 2);
        assert_eq!(keys.remembered(&second, 1, 2), None, "the oldest was forgotten");
        assert_eq!(keys.remembered(&first, 1, 2).as_deref(), Some("a"));
        assert_eq!(keys.remembered(&third, 1, 2).as_deref(), Some("c"));
        // A changed file is not remembered under its old size and time.
        assert_eq!(keys.remembered(&third, 9, 2), None);
    }

    #[test]
    fn a_cached_copy_is_found_without_hashing_and_only_after_hashing() {
        use gtk::gio::prelude::CancellableExt as _;

        let dir = scratch("cached");
        let original = dir.join("photo.jpg");
        std::fs::write(&original, b"pixels").unwrap();
        let location = Location::local(&original);

        // Nothing remembered yet: the cheap question answers no, without hashing.
        assert_eq!(find_cached(&location), None);
        // Hashing (here on this thread, as a worker would) remembers it, and the copy is its path.
        let copy = path_for_cancellable(&location, &Cancel::new()).unwrap();
        assert_eq!(find_cached(&location), None, "no copy file there yet");
        std::fs::write(&copy, b"upscaled").unwrap();
        assert_eq!(find_cached(&location), Some(copy.clone()));
        let _ = std::fs::remove_file(&copy);

        // A cancelled hash gives nothing.
        let dir = scratch("cancelled");
        let other = dir.join("photo.jpg");
        std::fs::write(&other, b"pixels").unwrap();
        let cancelled = Cancel::new();
        cancelled.cancel();
        assert!(path_for_cancellable(&Location::local(&other), &cancelled).is_err());
    }
}
