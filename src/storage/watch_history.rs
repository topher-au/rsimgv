//! The viewing history: how many times each picture or video has been viewed or played, and how long it has been
//! watched. It is kept in the metadata database, so one SQLite file holds both, and every window shares it.
//!
//! A file is known by its content hash, as its settings are (see `file_settings`), so its history follows it when it is
//! moved or renamed. The last path it was viewed at is kept for the history list; it is updated on each view, and is
//! indexed so the browse view can look a file up without reading it.
//!
//! The time kept is the time the file was actually watched, measured by the application: a video played at twice the
//! normal speed adds half the time a normal-speed play of the same length would, and one played at half speed adds twice
//! as much. It is not the video's playback position.
//!
//! For a video, the time is also kept for each of `HEAT_BUCKETS` equal parts of its length, so the parts watched the most
//! can be shown as a heatmap.

use std::path::Path;

use crate::vfs::Location;
use std::sync::{Mutex, MutexGuard, OnceLock};

pub use super::media_index::{WatchEntry, HEAT_BUCKETS};

use super::media_index::MediaIndex;

/// The viewing history of every file, in the metadata database.
pub struct WatchHistory {
    index: Mutex<MediaIndex>,
}

impl WatchHistory {
    /// Opens the history in `file`, creating it if it does not exist. Several windows, or processes, may share it.
    pub fn open(file: &Path) -> anyhow::Result<Self> {
        Ok(Self { index: Mutex::new(MediaIndex::open(file)?) })
    }

    /// The history of this app, opened the first time it is asked for. `None` if the database cannot be opened, which
    /// is not worth failing the application over.
    pub fn shared() -> Option<&'static Self> {
        static SHARED: OnceLock<Option<WatchHistory>> = OnceLock::new();
        SHARED
            .get_or_init(|| match Self::open(&MediaIndex::file()) {
                Ok(history) => Some(history),
                Err(err) => {
                    eprintln!("rsimgv: viewing history is off: {err:#}");
                    None
                }
            })
            .as_ref()
    }

    fn lock(&self) -> MutexGuard<'_, MediaIndex> {
        self.index.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Records that the file with content hash `hash` was watched at `path`: one more view if `viewed`, and `seconds`
    /// more time. A record is kept even for a file that was not watched long enough to count as a view, as long as some
    /// time was spent on it.
    pub fn record(&self, hash: &str, path: &Location, viewed: bool, seconds: f64) -> rusqlite::Result<()> {
        self.lock().record_watch(hash, path, viewed, seconds)
    }

    /// The history of the file with content hash `hash`, if it has been watched.
    pub fn entry(&self, hash: &str) -> rusqlite::Result<Option<WatchEntry>> {
        self.lock().watch_entry(hash)
    }

    /// The views and watched time of the file last seen at `path`, added up over every record that names it. This is
    /// for looking a file up in the browse view, where reading the file to find its content hash would be too slow.
    pub fn totals_at(&self, path: &Location) -> rusqlite::Result<Option<(u64, f64)>> {
        self.lock().watch_totals_at(path)
    }

    /// The rating of the file last seen at `path`, for looking a file up in the browse view.
    pub fn rating_at(&self, path: &Location) -> rusqlite::Result<Option<u8>> {
        self.lock().rating_at(path)
    }

    /// The most recently watched files, newest first, at most `limit`.
    pub fn recent(&self, limit: usize) -> rusqlite::Result<Vec<WatchEntry>> {
        self.lock().recent_watch(limit)
    }

    /// The rating, from 1 to 100, of the file with content hash `hash`, if it has one.
    pub fn rating(&self, hash: &str) -> rusqlite::Result<Option<u8>> {
        self.lock().rating(hash)
    }

    /// Rates the file with content hash `hash`, from 1 to 100, or takes its rating away with `None`.
    pub fn set_rating(&self, hash: &str, rating: Option<u8>) -> rusqlite::Result<()> {
        self.lock().set_rating(hash, rating)
    }

    /// When each view of the file with content hash `hash` counted, in Unix seconds, oldest first.
    pub fn plays(&self, hash: &str) -> rusqlite::Result<Vec<i64>> {
        self.lock().plays(hash)
    }

    /// Adds to the time the video with content hash `hash` was watched at each part of its length: `seconds[i]` goes to
    /// part `i` of `HEAT_BUCKETS` equal parts. The time is the time spent watching, as `record` counts it, so a part
    /// played faster adds less than one played at normal speed.
    pub fn record_heat(&self, hash: &str, seconds: &[f64]) -> rusqlite::Result<()> {
        self.lock().record_heat(hash, seconds)
    }

    /// The time the video with content hash `hash` was watched at each of its `HEAT_BUCKETS` equal parts, in seconds, or
    /// nothing if none is recorded. It is the data for a heatmap of the parts watched the most.
    pub fn heat(&self, hash: &str) -> rusqlite::Result<Vec<f64>> {
        self.lock().heat(hash)
    }

    /// Replaces the history of the file with content hash `hash`, last seen at `path`, as a server's is copied here.
    pub fn replace(&self, hash: &str, path: &Location, views: u64, watched_seconds: f64, plays: &[i64]) -> rusqlite::Result<()> {
        self.lock().replace_watch(hash, path, views, watched_seconds, plays)
    }

    /// Removes the history of the files with content hashes `hashes`, including the time watched at each part of a video.
    /// Their ratings are kept.
    pub fn forget(&self, hashes: &[String]) -> rusqlite::Result<()> {
        self.lock().forget_watch(hashes)
    }

    /// Removes the whole history, including the time watched at each part of a video. Ratings are kept.
    pub fn clear(&self) -> rusqlite::Result<()> {
        self.lock().clear_watch()
    }
}

/// A rating from 1 to 100 as five stars, such as `★★★☆☆`. One that is not a whole number of stars, as a server may give,
/// has its number after the stars.
pub fn rating_text(rating: u8) -> String {
    let filled = ((usize::from(rating) + 10) / 20).min(5);
    let stars: String = (0..5).map(|star| if star < filled { '★' } else { '☆' }).collect();
    if rating % 20 == 0 { stars } else { format!("{stars} {rating}") }
}

/// A span of watched time, in a compact form: `45s`, `3m 20s`, `2h 05m`, `3d 4h`.
pub fn format_duration(seconds: f64) -> String {
    let seconds = seconds.max(0.0).round() as u64;
    if seconds < 60 {
        return format!("{seconds}s");
    }
    let minutes = seconds / 60;
    if minutes < 60 {
        let rest = seconds % 60;
        return if rest == 0 { format!("{minutes}m") } else { format!("{minutes}m {rest}s") };
    }
    let hours = minutes / 60;
    if hours < 24 {
        let rest = minutes % 60;
        return if rest == 0 { format!("{hours}h") } else { format!("{hours}h {rest:02}m") };
    }
    let days = hours / 24;
    let rest = hours % 24;
    if rest == 0 { format!("{days}d") } else { format!("{days}d {rest}h") }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn history() -> (WatchHistory, PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("rsimgv-history-test-{}-{:?}", std::process::id(), std::thread::current().id()));
        let _ = std::fs::remove_dir_all(&dir);
        let file = dir.join("media-index.sqlite3");
        (WatchHistory::open(&file).unwrap(), dir.join("clip.mp4"), file)
    }

    #[test]
    fn views_and_time_add_up() {
        let (history, path, _) = history();
        history.record("abc", &crate::vfs::Location::local(&path), true, 30.0).unwrap();
        history.record("abc", &crate::vfs::Location::local(&path), true, 12.5).unwrap();
        history.record("abc", &crate::vfs::Location::local(&path), false, 7.5).unwrap();
        let entry = history.entry("abc").unwrap().unwrap();
        assert_eq!(entry.views, 2, "a play that did not count is not a view");
        assert!((entry.watched_seconds - 50.0).abs() < 1e-9, "all time spent watching counts");
        assert_eq!(entry.path, path);
        assert!(entry.last_viewed >= entry.first_viewed);
    }

    #[test]
    fn a_rating_is_written_as_stars() {
        assert_eq!(rating_text(60), "★★★☆☆");
        assert_eq!(rating_text(100), "★★★★★");
        assert_eq!(rating_text(73), "★★★★☆ 73");
    }

    #[test]
    fn each_counted_view_is_listed_with_when_it_was() {
        let (history, path, _) = history();
        history.record("abc", &crate::vfs::Location::local(&path), true, 30.0).unwrap();
        history.record("abc", &crate::vfs::Location::local(&path), false, 7.5).unwrap();
        history.record("abc", &crate::vfs::Location::local(&path), true, 3.0).unwrap();
        assert_eq!(history.plays("abc").unwrap().len(), 2, "only a view that counted is a play");
    }

    #[test]
    fn a_rating_is_set_and_taken_away() {
        let (history, _, _) = history();
        assert_eq!(history.rating("abc").unwrap(), None);
        history.set_rating("abc", Some(80)).unwrap();
        history.set_rating("abc", Some(60)).unwrap();
        assert_eq!(history.rating("abc").unwrap(), Some(60));
        history.set_rating("abc", None).unwrap();
        assert_eq!(history.rating("abc").unwrap(), None);
    }

    #[test]
    fn a_copied_history_replaces_what_was_there() {
        let (history, path, _) = history();
        let location = crate::vfs::Location::local(&path);
        history.record("abc", &location, true, 30.0).unwrap();
        history.replace("abc", &location, 3, 90.0, &[100, 200, 300]).unwrap();
        let entry = history.entry("abc").unwrap().unwrap();
        assert_eq!((entry.views, entry.watched_seconds, entry.first_viewed, entry.last_viewed), (3, 90.0, 100, 300));
        assert_eq!(history.plays("abc").unwrap(), vec![100, 200, 300]);
        history.replace("abc", &location, 0, 0.0, &[]).unwrap();
        assert_eq!(history.entry("abc").unwrap(), None);
        assert!(history.plays("abc").unwrap().is_empty());
    }

    #[test]
    fn time_watched_adds_up_for_each_part_of_a_video() {
        let (history, path, _) = history();
        assert!(history.heat("abc").unwrap().is_empty(), "a video never watched has no heat");
        let mut first = vec![0.0; HEAT_BUCKETS];
        first[0] = 2.0;
        first[HEAT_BUCKETS - 1] = 1.5;
        history.record_heat("abc", &first).unwrap();
        // Shorter than a full set, and with times that are not above zero, which add nothing.
        history.record_heat("abc", &[3.0, -1.0, 0.0, 0.25]).unwrap();
        let heat = history.heat("abc").unwrap();
        assert_eq!(heat.len(), HEAT_BUCKETS);
        assert_eq!((heat[0], heat[1], heat[3], heat[HEAT_BUCKETS - 1]), (5.0, 0.0, 0.25, 1.5));
        assert!(history.heat("other").unwrap().is_empty(), "each file keeps its own");
        let _ = path;
    }

    #[test]
    fn heat_is_cleared_with_the_history_and_follows_the_hash() {
        let (history, path, _) = history();
        let location = crate::vfs::Location::local(&path);
        history.record("abc", &location, true, 10.0).unwrap();
        history.record_heat("abc", &[1.0]).unwrap();
        // The same content seen at another path is the same file.
        history.record("abc", &crate::vfs::Location::local("/elsewhere/renamed.mp4"), false, 5.0).unwrap();
        history.record_heat("abc", &[1.0]).unwrap();
        assert_eq!(history.heat("abc").unwrap()[0], 2.0);
        history.replace("abc", &location, 0, 0.0, &[]).unwrap();
        assert!(history.heat("abc").unwrap().is_empty(), "a file with no history left has no heat");
        history.record_heat("abc", &[1.0]).unwrap();
        history.clear().unwrap();
        assert!(history.heat("abc").unwrap().is_empty());
    }

    #[test]
    fn forgetting_files_removes_their_history_and_heat_only() {
        let (history, path, _) = history();
        let location = crate::vfs::Location::local(&path);
        for hash in ["abc", "def", "ghi"] {
            history.record(hash, &location, true, 10.0).unwrap();
            history.record_heat(hash, &[1.0]).unwrap();
        }
        history.set_rating("abc", Some(80)).unwrap();
        history.forget(&["abc".to_owned(), "def".to_owned()]).unwrap();
        for hash in ["abc", "def"] {
            assert_eq!(history.entry(hash).unwrap(), None);
            assert!(history.plays(hash).unwrap().is_empty() && history.heat(hash).unwrap().is_empty());
        }
        assert!(history.entry("ghi").unwrap().is_some() && !history.heat("ghi").unwrap().is_empty(), "the others are kept");
        assert_eq!(history.rating("abc").unwrap(), Some(80), "a rating is not history");
    }

    #[test]
    fn a_flash_of_a_file_is_not_recorded() {
        let (history, path, _) = history();
        history.record("abc", &crate::vfs::Location::local(&path), false, 0.1).unwrap();
        assert_eq!(history.entry("abc").unwrap(), None);
    }

    #[test]
    fn a_rating_is_found_by_path_for_the_browse_view() {
        let (history, path, _) = history();
        let location = crate::vfs::Location::local(&path);
        history.record("one", &location, true, 10.0).unwrap();
        assert_eq!(history.rating_at(&location).unwrap(), None);
        history.set_rating("one", Some(80)).unwrap();
        assert_eq!(history.rating_at(&location).unwrap(), Some(80));
        assert_eq!(history.rating_at(&crate::vfs::Location::local("/elsewhere/clip.mp4")).unwrap(), None);
    }

    #[test]
    fn totals_are_found_by_path_for_the_browse_view() {
        let (history, path, _) = history();
        history.record("one", &crate::vfs::Location::local(&path), true, 10.0).unwrap();
        history.record("two", &crate::vfs::Location::local(&path), false, 5.0).unwrap();
        assert_eq!(history.totals_at(&crate::vfs::Location::local(&path)).unwrap(), Some((1, 15.0)));
        assert_eq!(history.totals_at(&crate::vfs::Location::local("/elsewhere/clip.mp4")).unwrap(), None);
    }

    #[test]
    fn recent_files_are_newest_first() {
        let (history, path, file) = history();
        history.record("old", &crate::vfs::Location::local(&path), true, 10.0).unwrap();
        history.record("new", &crate::vfs::Location::local(&path), true, 20.0).unwrap();
        // Make the order distinct even when both writes fall in the same second.
        let connection = rusqlite::Connection::open(file).unwrap();
        connection.execute("UPDATE watch SET last_viewed = 100 WHERE hash = 'old'", []).unwrap();
        connection.execute("UPDATE watch SET last_viewed = 200 WHERE hash = 'new'", []).unwrap();
        let recent = history.recent(10).unwrap();
        assert_eq!(recent.iter().map(|entry| entry.hash.as_str()).collect::<Vec<_>>(), ["new", "old"]);
        assert_eq!(recent[0].watched_seconds, 20.0);
    }

    #[test]
    fn clearing_empties_the_history() {
        let (history, path, _) = history();
        history.record("abc", &crate::vfs::Location::local(&path), true, 10.0).unwrap();
        history.clear().unwrap();
        assert!(history.recent(10).unwrap().is_empty());
        assert_eq!(history.entry("abc").unwrap(), None);
    }

    #[test]
    fn durations_are_compact_and_readable() {
        assert_eq!(format_duration(0.0), "0s");
        assert_eq!(format_duration(45.4), "45s");
        assert_eq!(format_duration(60.0), "1m");
        assert_eq!(format_duration(200.0), "3m 20s");
        assert_eq!(format_duration(3600.0), "1h");
        assert_eq!(format_duration(7500.0), "2h 05m");
        assert_eq!(format_duration(86_400.0 + 4.0 * 3600.0), "1d 4h");
    }
}
