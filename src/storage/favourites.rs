//! Which files are favourites, kept by path in the metadata database so the browse view can look a file up without
//! reading its content hash.

use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use crate::vfs::{favourite_target as target, Location};

use super::media_index::MediaIndex;

/// The favourite files.
pub struct Favourites {
    index: Arc<Mutex<MediaIndex>>,
}

impl Favourites {
    /// Opens the favourites in `file`, creating the database if it does not exist.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn open(file: &Path) -> anyhow::Result<Self> {
        Ok(Self { index: Arc::new(Mutex::new(MediaIndex::open(file)?)) })
    }

    /// The favourites of this app, on the one shared database connection (see `media_index::shared`), opened the
    /// first time they are asked for. `None` if the database cannot be opened right now. A failure is not cached:
    /// the shared open is retried on a later call (throttled by `media_index::shared`).
    pub fn shared() -> Option<&'static Self> {
        static SHARED: OnceLock<Favourites> = OnceLock::new();
        if let Some(favourites) = SHARED.get() {
            return Some(favourites);
        }
        let index = super::media_index::shared()?;
        Some(SHARED.get_or_init(|| Self { index }))
    }

    fn lock(&self) -> MutexGuard<'_, MediaIndex> {
        self.index.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Whether the file at `path` is a favourite. A file in the favourites folder is the favourite it stands for.
    pub fn contains(&self, path: &Location) -> rusqlite::Result<bool> {
        // Resolved before the lock is taken: resolving reads the favourites, which takes the lock itself.
        let file = target(path);
        self.lock().is_favourite(&file)
    }

    /// Makes the file at `path` a favourite, or takes it back. A file in the favourites folder is the favourite it
    /// stands for.
    pub fn set(&self, path: &Location, favourite: bool) -> rusqlite::Result<()> {
        let file = target(path);
        self.lock().set_favourite(&file, favourite)
    }

    /// Makes each of `items` a favourite, or takes it back, as one transaction: either every change is kept or
    /// none is. A file in the favourites folder is the favourite it stands for, as in [`set`](Self::set).
    pub fn set_many(&self, items: &[(Location, bool)]) -> rusqlite::Result<()> {
        // Resolved before the lock is taken, as in `contains`: resolving reads the favourites, which takes the lock itself.
        let resolved: Vec<(Location, bool)> = items.iter().map(|(path, favourite)| (target(path), *favourite)).collect();
        self.lock().set_favourites(&resolved)
    }

    /// Every favourite, in the order they were made.
    pub fn all(&self) -> rusqlite::Result<Vec<Location>> {
        self.lock().favourites()
    }
}

/// Whether the file at `path` is a favourite. A file is not one if the favourites cannot be read.
pub fn is_favourite(path: &Location) -> bool {
    Favourites::shared().is_some_and(|favourites| favourites.contains(path).unwrap_or(false))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_favourite_can_be_made_and_taken_back() {
        let dir = std::env::temp_dir().join(format!("rsimgv-favourites-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let favourites = Favourites::open(&dir.join("media-index.sqlite3")).unwrap();
        let path = Location::local(&dir.join("clip.mp4"));
        assert!(!favourites.contains(&path).unwrap());
        favourites.set(&path, true).unwrap();
        favourites.set(&path, true).unwrap();
        assert!(favourites.contains(&path).unwrap());
        assert_eq!(favourites.all().unwrap(), [path.clone()]);
        favourites.set(&path, false).unwrap();
        assert!(!favourites.contains(&path).unwrap());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_batch_of_favourites_is_made_and_taken_back_together() {
        let dir = std::env::temp_dir().join(format!("rsimgv-favourites-batch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let favourites = Favourites::open(&dir.join("media-index.sqlite3")).unwrap();
        let (first, second) = (Location::local(&dir.join("one.mp4")), Location::local(&dir.join("two.mp4")));
        favourites.set_many(&[(first.clone(), true), (second.clone(), true)]).unwrap();
        assert!(favourites.contains(&first).unwrap() && favourites.contains(&second).unwrap());
        favourites.set_many(&[(first.clone(), false), (second.clone(), false)]).unwrap();
        assert!(!favourites.contains(&first).unwrap() && !favourites.contains(&second).unwrap());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
