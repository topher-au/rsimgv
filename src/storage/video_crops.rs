//! The crop locked for a video, kept by path in the metadata database so the thumbnail maker can use it without
//! reading the video's content hash.

use std::path::Path;

use crate::vfs::Location;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use crate::mpv::framing::CropRect;

use super::media_index::MediaIndex;

/// The locked crops of every video.
pub struct VideoCrops {
    index: Arc<Mutex<MediaIndex>>,
}

impl VideoCrops {
    /// Opens the crops in `file`, creating the database if it does not exist.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn open(file: &Path) -> anyhow::Result<Self> {
        Ok(Self { index: Arc::new(Mutex::new(MediaIndex::open(file)?)) })
    }

    /// The crops of this app, on the one shared database connection (see `media_index::shared`), opened the first
    /// time one is asked for. `None` if the database cannot be opened right now. A failure is not cached: the
    /// shared open is retried on a later call (throttled by `media_index::shared`).
    pub fn shared() -> Option<&'static Self> {
        static SHARED: OnceLock<VideoCrops> = OnceLock::new();
        if let Some(crops) = SHARED.get() {
            return Some(crops);
        }
        let index = super::media_index::shared()?;
        Some(SHARED.get_or_init(|| Self { index }))
    }

    fn lock(&self) -> MutexGuard<'_, MediaIndex> {
        self.index.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The crop locked for the video at `path`, if one is.
    pub fn get(&self, path: &Location) -> rusqlite::Result<Option<CropRect>> {
        self.lock().video_crop(path)
    }

    /// Keeps `crop` for the video at `path`, or clears it for `None`.
    pub fn set(&self, path: &Location, crop: Option<CropRect>) -> rusqlite::Result<()> {
        self.lock().set_video_crop(path, crop)
    }
}
