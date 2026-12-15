//! The caches kept on disk under the user's cache folder (`~/.cache/rsimgv`), and clearing them. Each cache
//! can be measured and cleared on its own: clearing takes away its files and frees their space, and what was
//! kept is made again when it is next wanted. The pictures and videos themselves are never touched.

use std::path::{Path, PathBuf};

use super::thumbnail::SIZES;

/// A cache kept on disk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cache {
    /// Still thumbnails, a folder per size.
    Thumbnails,
    /// The frames of a video's hover sequence.
    Frames,
    /// How long each video was found to be, so its frames can be spread through it.
    Durations,
    /// Local copies of files that have no path of their own, for ffmpeg and the player.
    Copies,
    /// Every cache above.
    All,
}

/// Every cache there is, on its own.
pub const CACHES: [Cache; 4] = [Cache::Thumbnails, Cache::Frames, Cache::Durations, Cache::Copies];

impl Cache {
    /// What this cache is called, as a sentence starts it.
    pub fn label(self) -> &'static str {
        match self {
            Cache::Thumbnails => "thumbnails",
            Cache::Frames => "video frames",
            Cache::Durations => "video durations",
            Cache::Copies => "file copies",
            Cache::All => "all caches",
        }
    }

    /// The folders this cache is kept in, under `root`.
    pub fn folders(self, root: &Path) -> Vec<PathBuf> {
        match self {
            Cache::Thumbnails => SIZES.iter().map(|size| root.join(size.to_string())).collect(),
            Cache::Frames => vec![root.join("frames")],
            Cache::Durations => vec![root.join("durations")],
            Cache::Copies => vec![root.join("vfs")],
            Cache::All => CACHES.iter().flat_map(|cache| cache.folders(root)).collect(),
        }
    }
}

/// A count of files as a phrase: `1 file`, or `12 files`.
pub fn files_text(files: u64) -> String {
    format!("{files} file{}", if files == 1 { "" } else { "s" })
}

/// The folder every cache is under.
pub fn root() -> PathBuf {
    gtk::glib::user_cache_dir().join("rsimgv")
}

/// How many files `cache` holds on disk and how many bytes they take.
pub fn measure(cache: Cache) -> (u64, u64) {
    measure_folders(&cache.folders(&root()))
}

/// How many files the folders hold and how many bytes they take.
fn measure_folders(folders: &[PathBuf]) -> (u64, u64) {
    let (mut files, mut bytes) = (0, 0);
    let mut stack: Vec<PathBuf> = folders.to_vec();
    while let Some(folder) = stack.pop() {
        let Ok(read) = std::fs::read_dir(&folder) else { continue };
        for entry in read.flatten() {
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                stack.push(entry.path());
            } else if let Ok(metadata) = entry.metadata() {
                files += 1;
                bytes += metadata.len();
            }
        }
    }
    (files, bytes)
}

/// What a clear took away.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Cleared {
    pub files: u64,
    pub bytes: u64,
    /// Files that could not be taken away, and are still there.
    pub failed: u64,
}

/// Clears `cache` on disk: every file in its folders is deleted, and the folders left empty for what comes
/// next. A file being written at the same moment may survive it; the next clear, or the start-up sweep in
/// ninety days, takes it.
pub fn clear(cache: Cache) -> Cleared {
    clear_folders(&cache.folders(&root()))
}

/// Measures `cache` on a worker thread, and calls `done` on the main loop with how many files it holds and
/// how many bytes they take.
pub fn measure_async(cache: Cache, done: impl FnOnce((u64, u64)) + 'static) {
    run_async(move || measure(cache), done);
}

/// Clears `cache` on a worker thread, and calls `done` on the main loop with what was taken away.
pub fn clear_async(cache: Cache, done: impl FnOnce(Cleared) + 'static) {
    run_async(move || clear(cache), done);
}

/// Runs `work` on a worker thread and calls `done` with its answer on the main loop, polling a shared cell:
/// the answer is small, and a moment's wait between polls is nothing beside the work.
fn run_async<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static, done: impl FnOnce(T) + 'static) {
    use std::sync::{Arc, Mutex};
    let shared = Arc::new(Mutex::new(None));
    let writer = shared.clone();
    drop(gtk::gio::spawn_blocking(move || {
        let answer = work();
        if let Ok(mut slot) = writer.lock() {
            *slot = Some(answer);
        }
    }));
    gtk::glib::spawn_future_local(async move {
        loop {
            let ready = shared.lock().ok().and_then(|mut slot| slot.take());
            if let Some(answer) = ready {
                done(answer);
                return;
            }
            gtk::glib::timeout_future(std::time::Duration::from_millis(50)).await;
        }
    });
}

/// Clears the folders: every file in them is deleted and counted, and the folders left empty.
fn clear_folders(folders: &[PathBuf]) -> Cleared {
    let mut cleared = Cleared::default();
    for folder in folders {
        clear_folder(folder, &mut cleared);
    }
    cleared
}

/// Clears one folder, its subfolders left empty behind it.
fn clear_folder(folder: &Path, cleared: &mut Cleared) {
    let mut subfolders: Vec<PathBuf> = Vec::new();
    let mut stack = vec![folder.to_path_buf()];
    while let Some(current) = stack.pop() {
        let Ok(read) = std::fs::read_dir(&current) else { continue };
        for entry in read.flatten() {
            let path = entry.path();
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                subfolders.push(path.clone());
                stack.push(path);
            } else {
                let size = entry.metadata().map_or(0, |metadata| metadata.len());
                match std::fs::remove_file(&path) {
                    Ok(()) => {
                        cleared.files += 1;
                        cleared.bytes += size;
                    }
                    Err(_) => cleared.failed += 1,
                }
            }
        }
    }
    subfolders.sort_by_key(|path| std::cmp::Reverse(path.components().count()));
    for subfolder in subfolders {
        let _ = std::fs::remove_dir(&subfolder);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rsimgv-caches-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn measuring_and_clearing_counts_what_was_there() {
        let root = scratch("clear");
        let nested = root.join("a").join("b");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(root.join("a").join("one.jpg"), [1; 100]).unwrap();
        std::fs::write(nested.join("two.jpg"), [2; 23]).unwrap();
        std::fs::write(root.join("keep.txt"), [3; 5]).unwrap();
        assert_eq!(measure_folders(&[root.join("a")]), (2, 123));
        assert_eq!(clear_folders(&[root.join("a")]), Cleared { files: 2, bytes: 123, failed: 0 });
        assert_eq!(measure_folders(&[root.join("a")]), (0, 0));
        assert!(root.join("keep.txt").exists(), "only the cleared folders are emptied");
        assert!(root.join("a").exists(), "the folder itself stays");
        assert!(!nested.exists(), "its subfolders go");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn each_cache_has_its_folders() {
        let root = Path::new("/cache/rsimgv");
        assert_eq!(Cache::Thumbnails.folders(root).len(), SIZES.len());
        assert_eq!(Cache::Frames.folders(root), [root.join("frames")]);
        assert_eq!(Cache::Durations.folders(root), [root.join("durations")]);
        assert_eq!(Cache::Copies.folders(root), [root.join("vfs")]);
        assert_eq!(Cache::All.folders(root).len(), SIZES.len() + 3);
    }
}
