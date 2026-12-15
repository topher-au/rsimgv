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
//! For a video, the time is also kept for each part of its length, so the parts watched the most can be shown as a
//! heatmap. The parts are 5 to 30 seconds long (see `heat_part_seconds`), and a part only gets time from a visit that
//! watched at least a quarter of it (see `SessionHeat`).

use std::path::Path;

use crate::vfs::Location;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

pub use super::media_index::WatchEntry;

use super::media_index::MediaIndex;

/// The viewing history of every file, in the metadata database.
pub struct WatchHistory {
    index: Arc<Mutex<MediaIndex>>,
}

impl WatchHistory {
    /// Opens the history in `file`, creating it if it does not exist. Several windows, or processes, may share it.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn open(file: &Path) -> anyhow::Result<Self> {
        Ok(Self { index: Arc::new(Mutex::new(MediaIndex::open(file)?)) })
    }

    /// The history of this app, on the one shared database connection (see `media_index::shared`), opened the first
    /// time it is asked for. `None` if the database cannot be opened right now, which is not worth failing the
    /// application over. A failure here is not cached: the shared open is retried on a later call (throttled by
    /// `media_index::shared`), so a transient failure does not turn the history off for the whole run.
    pub fn shared() -> Option<&'static Self> {
        static SHARED: OnceLock<WatchHistory> = OnceLock::new();
        if let Some(history) = SHARED.get() {
            return Some(history);
        }
        let index = super::media_index::shared()?;
        Some(SHARED.get_or_init(|| Self { index }))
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

    /// The history of every watched file, at the path each was last seen at, newest first.
    pub fn all(&self) -> rusqlite::Result<Vec<WatchEntry>> {
        self.lock().all_watch()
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

    /// Adds to the time the video with content hash `hash` was watched at each part of its length, the parts being
    /// `part_seconds` long: `seconds[i]` goes to part `i`. The time is the video time played, so a part adds the same
    /// however fast it was played.
    pub fn record_heat(&self, hash: &str, part_seconds: f64, seconds: &[f64]) -> rusqlite::Result<()> {
        self.lock().record_heat(hash, part_seconds, seconds)
    }

    /// The length of the parts of the video with content hash `hash` that its time watched is kept for, and the time it
    /// was watched at each, in seconds. The time is empty if none is recorded. It is the data for a heatmap.
    pub fn heat(&self, hash: &str) -> rusqlite::Result<(f64, Vec<f64>)> {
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

/// How many parts a video is divided into for its heatmap, when that keeps them between the shortest and longest length.
const HEAT_TARGET_PARTS: f64 = 200.0;
/// The shortest and longest a part of a video is, in seconds.
pub const HEAT_PART_SECONDS: (f64, f64) = (5.0, 30.0);
/// How many pieces a part is divided into to tell how much of it was watched. A part's pieces are bits of one word.
const WATCH_PIECES: usize = 64;

/// How long each part of a video `duration` seconds long is for its heatmap: it is divided into about 200 parts, which
/// are not made shorter than 5 seconds, or longer than 30.
pub fn heat_part_seconds(duration: f64) -> f64 {
    (duration / HEAT_TARGET_PARTS).clamp(HEAT_PART_SECONDS.0, HEAT_PART_SECONDS.1)
}

/// How many parts a video `duration` seconds long has for its heatmap, the last being shorter if it is not whole.
pub fn heat_parts(duration: f64) -> usize {
    (duration / heat_part_seconds(duration)).ceil().max(1.0) as usize
}

/// What one visit to a video watched, part by part: the time spent at each part, and which pieces of it played. A part
/// only counts once at least a quarter of its pieces have, wherever in the part they are, so skimming through a part, or
/// seeking past it, heats nothing.
#[derive(Debug, Clone, Default)]
pub struct SessionHeat {
    duration: f64,
    part_seconds: f64,
    parts: Vec<(f64, u64)>,
}

impl SessionHeat {
    /// Adds `seconds` of watching while the video played from `from` to `to`, both in seconds into it of `duration` seconds.
    /// The time is shared out among the parts the span covers, and the pieces it covers are marked as watched. With no
    /// span, as after a seek, the time goes to the part at `from` and nothing is marked.
    pub fn add(&mut self, duration: f64, from: f64, to: f64, seconds: f64) {
        if !(duration > 0.0 && from.is_finite() && to.is_finite()) {
            return;
        }
        let part_seconds = heat_part_seconds(duration);
        if (part_seconds - self.part_seconds).abs() > 1e-6 {
            self.parts.clear();
        }
        self.duration = duration;
        self.part_seconds = part_seconds;
        self.parts.resize(heat_parts(duration), (0.0, 0));
        let last = self.parts.len() - 1;
        let at = |time: f64| ((time.max(0.0) / part_seconds) as usize).min(last);
        let (from, to) = (from.clamp(0.0, duration), to.clamp(0.0, duration));
        if to <= from {
            self.parts[at(from)].0 += seconds;
            return;
        }
        let piece = part_seconds / WATCH_PIECES as f64;
        for index in at(from)..=at(to) {
            let start = index as f64 * part_seconds;
            let (a, b) = (from.max(start), to.min(start + part_seconds));
            if b <= a {
                continue;
            }
            self.parts[index].0 += seconds * (b - a) / (to - from);
            // A piece is watched when its middle was played, so the pieces of back to back spans are each marked once.
            for bit in 0..WATCH_PIECES {
                let middle = start + (bit as f64 + 0.5) * piece;
                if middle >= a && middle < b {
                    self.parts[index].1 |= 1 << bit;
                }
            }
        }
    }

    /// How long each part is that `seconds` has the time for.
    pub fn part_seconds(&self) -> f64 {
        self.part_seconds
    }

    /// The time spent at each part, first part first, with that of a part that has less than the share `min_watched`
    /// of it, from 0 to 1, watched left out.
    pub fn seconds(&self, min_watched: f64) -> Vec<f64> {
        self.parts
            .iter()
            .enumerate()
            .map(|(index, &(seconds, pieces))| if self.watched_enough(index, pieces, min_watched) { seconds } else { 0.0 })
            .collect()
    }

    /// Whether `pieces`, the pieces played of part `index`, are the share `min_watched` of its pieces or more. The last
    /// part may be shorter than the rest, and has fewer.
    fn watched_enough(&self, index: usize, pieces: u64, min_watched: f64) -> bool {
        let length = (self.duration - index as f64 * self.part_seconds).min(self.part_seconds);
        let piece = self.part_seconds / WATCH_PIECES as f64;
        let existing = (0..WATCH_PIECES).filter(|&bit| (bit as f64 + 0.5) * piece < length).count().max(1);
        let played = (pieces.count_ones() as usize).min(existing);
        played as f64 >= existing as f64 * min_watched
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
        assert_eq!(history.heat("abc").unwrap(), (0.0, Vec::new()), "a video never watched has no heat");
        history.record_heat("abc", 5.0, &[2.0, 0.0, 0.0, 0.0, 1.5]).unwrap();
        // Shorter than a full set, and with times that are not above zero, which add nothing.
        history.record_heat("abc", 5.0, &[3.0, -1.0, 0.0, 0.25]).unwrap();
        let (length, heat) = history.heat("abc").unwrap();
        assert_eq!((length, heat.len()), (5.0, 5));
        assert_eq!((heat[0], heat[1], heat[3], heat[4]), (5.0, 0.0, 0.25, 1.5));
        assert_eq!(history.heat("other").unwrap().1.len(), 0, "each file keeps its own");
        // Time for parts of another length cannot be added to it, so it is replaced.
        history.record_heat("abc", 10.0, &[0.0, 4.0]).unwrap();
        assert_eq!(history.heat("abc").unwrap(), (10.0, vec![0.0, 4.0]));
        let _ = path;
    }

    #[test]
    fn parts_are_between_five_and_thirty_seconds_long() {
        assert_eq!(heat_part_seconds(60.0), 5.0);
        assert_eq!(heat_part_seconds(3_000.0), 15.0);
        assert_eq!(heat_part_seconds(100_000.0), 30.0);
        assert_eq!(heat_parts(3.0), 1);
        assert_eq!(heat_parts(61.0), 13);
        assert_eq!(heat_parts(3_000.0), 200);
    }

    #[test]
    fn a_part_counts_once_a_quarter_of_it_was_watched() {
        // A 60 second video has twelve parts of 5 seconds.
        let watched = |spans: &[(f64, f64)]| {
            let mut heat = SessionHeat::default();
            for &(from, to) in spans {
                heat.add(60.0, from, to, to - from);
            }
            heat.seconds(0.25)
        };
        let first_part = |heat: Vec<f64>| heat[0];
        assert_eq!(first_part(watched(&[(0.0, 1.0)])), 0.0, "less than a quarter");
        assert_eq!(first_part(watched(&[(0.0, 1.25)])), 1.25, "the first quarter");
        assert_eq!(first_part(watched(&[(3.75, 5.0)])), 1.25, "the last quarter");
        assert!((first_part(watched(&[(0.0, 0.7), (4.3, 5.0)])) - 1.4).abs() < 1e-9, "an eighth at each end, in any pieces");
        assert_eq!(first_part(watched(&[(0.0, 0.5), (4.5, 5.0)])), 0.0, "a tenth at each end is not enough");
        // Back to back spans, as the ticks of one play make, count each piece once.
        let ticks = |count: u32| -> Vec<(f64, f64)> { (0..count).map(|tick| (f64::from(tick) * 0.1, f64::from(tick + 1) * 0.1)).collect() };
        assert_eq!(first_part(watched(&ticks(10))), 0.0, "one second in ticks is still less than a quarter");
        assert!((first_part(watched(&ticks(20))) - 2.0).abs() < 1e-9, "two seconds in ticks is more");
        // A span across parts shares its time out, and each part has to have enough of its own; a seek, which has no span,
        // marks nothing.
        let across = watched(&[(3.75, 5.25)]);
        assert_eq!((across[0], across[1]), (1.25, 0.0), "a quarter of the first part counts, a twentieth of the second does not");
        let mut heat = SessionHeat::default();
        heat.add(60.0, 12.0, 12.0, 0.25);
        assert_eq!(heat.seconds(0.25).iter().sum::<f64>(), 0.0);
    }

    #[test]
    fn a_shorter_last_part_needs_a_quarter_of_what_it_has() {
        // 62 seconds: twelve parts of 5 and a last one of 2.
        let mut heat = SessionHeat::default();
        heat.add(62.0, 60.0, 60.6, 0.6);
        assert_eq!(heat.seconds(0.25)[12], 0.6);
        let mut heat = SessionHeat::default();
        heat.add(62.0, 60.0, 60.4, 0.4);
        assert_eq!(heat.seconds(0.25)[12], 0.0);
    }

    #[test]
    fn heat_is_cleared_with_the_history_and_follows_the_hash() {
        let (history, path, _) = history();
        let location = crate::vfs::Location::local(&path);
        history.record("abc", &location, true, 10.0).unwrap();
        history.record_heat("abc", 5.0, &[1.0]).unwrap();
        // The same content seen at another path is the same file.
        history.record("abc", &crate::vfs::Location::local("/elsewhere/renamed.mp4"), false, 5.0).unwrap();
        history.record_heat("abc", 5.0, &[1.0]).unwrap();
        assert_eq!(history.heat("abc").unwrap().1[0], 2.0);
        history.replace("abc", &location, 0, 0.0, &[]).unwrap();
        assert!(history.heat("abc").unwrap().1.is_empty(), "a file with no history left has no heat");
        history.record_heat("abc", 5.0, &[1.0]).unwrap();
        history.clear().unwrap();
        assert!(history.heat("abc").unwrap().1.is_empty());
    }

    #[test]
    fn forgetting_files_removes_their_history_and_heat_only() {
        let (history, path, _) = history();
        let location = crate::vfs::Location::local(&path);
        for hash in ["abc", "def", "ghi"] {
            history.record(hash, &location, true, 10.0).unwrap();
            history.record_heat(hash, 5.0, &[1.0]).unwrap();
        }
        history.set_rating("abc", Some(80)).unwrap();
        history.forget(&["abc".to_owned(), "def".to_owned()]).unwrap();
        for hash in ["abc", "def"] {
            assert_eq!(history.entry(hash).unwrap(), None);
            assert!(history.plays(hash).unwrap().is_empty() && history.heat(hash).unwrap().1.is_empty());
        }
        assert!(history.entry("ghi").unwrap().is_some() && !history.heat("ghi").unwrap().1.is_empty(), "the others are kept");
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

    #[test]
    fn histories_on_one_shared_index_see_each_others_writes() {
        let (_, path, file) = history();
        let index = std::sync::Arc::new(std::sync::Mutex::new(MediaIndex::open(&file).unwrap()));
        let first = WatchHistory { index: index.clone() };
        let second = WatchHistory { index };
        first.record("abc", &crate::vfs::Location::local(&path), true, 10.0).unwrap();
        assert_eq!(second.entry("abc").unwrap().unwrap().views, 1, "the second history reads what the first wrote, on the same connection");
    }
}
