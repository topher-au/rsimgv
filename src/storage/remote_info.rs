//! What another system, such as Stash, is known to say of each file: its title, tags, performers and rating,
//! kept in the metadata database by path. Displayed at once where files were already asked about in an
//! earlier run, so browsing does not wait on the server for them again until what was kept goes stale.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use crate::vfs::Location;

use super::media_index::{MediaIndex, StoredRemote};

/// What other systems are known to say of the files asked about.
pub struct RemoteInfo {
    index: Arc<Mutex<MediaIndex>>,
}

impl RemoteInfo {
    /// Opens the store in `file`, creating the database if it does not exist.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn open(file: &Path) -> anyhow::Result<Self> {
        Ok(Self { index: Arc::new(Mutex::new(MediaIndex::open(file)?)) })
    }

    /// The store of this app, on the one shared database connection (see `media_index::shared`), opened the first
    /// time one is asked for. `None` if the database cannot be opened right now. A failure is not cached: the
    /// shared open is retried on a later call (throttled by `media_index::shared`), so a transient failure does
    /// not turn this store off for the whole run.
    pub fn shared() -> Option<&'static Self> {
        static SHARED: OnceLock<RemoteInfo> = OnceLock::new();
        if let Some(store) = SHARED.get() {
            return Some(store);
        }
        let index = super::media_index::shared()?;
        Some(SHARED.get_or_init(|| Self { index }))
    }

    fn lock(&self) -> MutexGuard<'_, MediaIndex> {
        self.index.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// What is kept of the file at `path`, if it was fetched.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn get(&self, path: &Location) -> Option<StoredRemote> {
        self.lock().remote_info(path).ok().flatten()
    }

    /// What is kept of each of `paths`, by path, in one pass.
    pub fn get_many(&self, paths: &[Location]) -> HashMap<Location, StoredRemote> {
        self.lock().remote_infos(paths).map(|found| found.into_iter().collect()).unwrap_or_default()
    }

    /// Keeps what another system now says of the file at `path`, fetched now. Where it has none that is
    /// this file, `found` is false and the rest are empty, so it is not asked again until it goes stale.
    pub fn put(
        &self,
        path: &Location,
        found: bool,
        title: Option<&str>,
        tags: &[String],
        performers: &[String],
        rating: Option<u8>,
    ) {
        if let Err(err) = self.lock().set_remote_info(path, found, title, tags, performers, rating) {
            eprintln!("rsimgv: could not keep what another system knows of a file: {err}");
        }
    }

    /// Gives the file at `path` this remote title where one was kept for it.
    pub fn set_title(&self, path: &Location, title: Option<&str>) {
        if let Err(err) = self.lock().set_remote_title(path, title) {
            eprintln!("rsimgv: could not keep a file's remote title: {err}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_info_round_trips_and_a_title_can_be_changed() {
        let dir = std::env::temp_dir().join(format!("rsimgv-remote-info-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = RemoteInfo::open(&dir.join("media-index.sqlite3")).unwrap();
        let path = crate::vfs::Location::local(&dir.join("clip.mp4"));
        let other = crate::vfs::Location::local(&dir.join("other.mp4"));
        assert_eq!(store.get(&path), None);
        store.put(&path, true, Some("A Title"), &["one".to_owned()], &["Ada".to_owned()], Some(80));
        let kept = store.get(&path).unwrap();
        assert!(kept.found);
        assert_eq!(kept.title.as_deref(), Some("A Title"));
        assert_eq!(kept.tags, ["one"]);
        assert_eq!(kept.performers, ["Ada"]);
        assert_eq!(kept.rating, Some(80));
        assert!(kept.fetched_at > 0);
        store.put(&other, false, None, &[], &[], None);
        let many = store.get_many(&[path.clone(), other.clone()]);
        assert_eq!(many.len(), 2);
        assert!(!many[&other].found);
        store.set_title(&path, Some("New Title"));
        assert_eq!(store.get(&path).unwrap().title.as_deref(), Some("New Title"));
        assert_eq!(store.get(&path).unwrap().tags, ["one"], "the rest is kept as it was");
        store.set_title(&path, None);
        assert_eq!(store.get(&path).unwrap().title, None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
