//! The playlist: pictures and videos in the order the user chooses, wherever they are, apart from the folder being
//! browsed. There is one, which the windows share, kept as XSPF in `playlist.xspf` beside the settings file. Pure: no GTK.

pub mod format;

use std::cell::RefCell;
use std::collections::hash_map::RandomState;
use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasher, Hasher};
use std::io;
use std::path::{Path, PathBuf};

use format::Format;

use crate::settings::config_path;
use crate::vfs::Location;

/// Each path appears once, so an item is known by its path, and adding one twice changes nothing.
///
/// The items are kept in the order the user made them, which is what is saved. Shuffling makes a second order, in
/// `shuffled`, that is what the list shows and plays in while it is on. Changing the order in one leaves the other as
/// it was, and removing an item removes it from both.
#[derive(Debug, Clone, Default)]
pub struct Playlist {
    items: Vec<Location>,
    shuffled: Option<Vec<Location>>,
    members: HashSet<Location>,
    /// The index, in `order`, of the item last shown, which playing starts from.
    current: Option<usize>,
    /// The titles given to items, where they differ from the item's file name. An item without one is shown by that.
    titles: HashMap<Location, String>,
    /// The durations of items, in seconds, where they have been read or were saved with the playlist.
    durations: HashMap<Location, f64>,
    /// The items that have been played, so the panel can mark them.
    played: HashSet<Location>,
    /// The file the playlist was last loaded from or saved to, which saving it again writes to.
    source: Option<Location>,
}

/// Two playlists are the same when their items, orders, current item, titles, durations and played items are. The
/// file a playlist was loaded from or saved to is where it goes next, not part of what the playlist holds, so it is
/// not compared.
impl PartialEq for Playlist {
    fn eq(&self, other: &Self) -> bool {
        self.items == other.items
            && self.shuffled == other.shuffled
            && self.members == other.members
            && self.current == other.current
            && self.titles == other.titles
            && self.durations == other.durations
            && self.played == other.played
    }
}

impl Eq for Playlist {}

/// Where `Playlist::move_items` takes a group of items: one place up or down, or to the start or the end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shift {
    Up,
    Down,
    Start,
    End,
}

impl Shift {
    /// The shift `name` names: `up`, `down`, `start` or `end`.
    pub fn from_name(name: &str) -> Option<Shift> {
        match name {
            "up" => Some(Shift::Up),
            "down" => Some(Shift::Down),
            "start" => Some(Shift::Start),
            "end" => Some(Shift::End),
            _ => None,
        }
    }
}

impl Playlist {
    /// The file the playlist was last loaded from or saved to, if it was.
    pub fn source(&self) -> Option<&Location> {
        self.source.as_ref()
    }

    /// Sets the file the playlist was last loaded from or saved to.
    pub fn set_source(&mut self, source: Option<Location>) {
        self.source = source;
    }

    /// The title the item at `path` is shown by: the one it was given, else its file name.
    pub fn title(&self, path: &Location) -> String {
        self.titles.get(path).cloned().unwrap_or_else(|| format::default_title(path))
    }

    /// The title given to the item at `path` in the playlist, where it was given one: where none was, the item
    /// is shown by its file name, or by a title another system knows it by.
    pub fn custom_title(&self, path: &Location) -> Option<String> {
        self.titles.get(path).cloned()
    }

    /// Gives the item at `path` the title `title`, or, if `title` is empty or is its file name, takes the title back.
    /// A path that is not in the playlist is left alone, so a title cannot outlive the item or wait for it to be added.
    pub fn set_title(&mut self, path: &Location, title: &str) {
        if !self.members.contains(path) {
            return;
        }
        let title = title.trim();
        if title.is_empty() || title == format::default_title(path) {
            self.titles.remove(path);
        } else {
            self.titles.insert(path.clone(), title.to_owned());
        }
    }

    /// Adds the entries not already there, each with the title it was given if it was given one, as `add` does.
    pub fn add_with_titles(&mut self, entries: impl IntoIterator<Item = (Location, Option<String>)>) -> usize {
        let mut titled = Vec::new();
        let added = self.add(entries.into_iter().map(|(path, title)| {
            titled.push((path.clone(), title));
            path
        }));
        for (path, title) in titled {
            if let Some(title) = title {
                self.set_title(&path, &title);
            }
        }
        added
    }

    /// Puts the items the shown order holds in the order `key` gives, lowest first, or highest first if `descending`.
    /// The sort is stable, so items with equal keys keep the order they were in. It changes the order shown, as moving
    /// an item does: the made order is kept while shuffling, and changed when it is not.
    pub fn sort_shown_by<K: Ord>(&mut self, key: impl Fn(&Location) -> K, descending: bool) {
        let current = self.current_path().cloned();
        let order = self.order_mut();
        if descending {
            order.sort_by_cached_key(|path| std::cmp::Reverse(key(path)));
        } else {
            order.sort_by_cached_key(|path| key(path));
        }
        self.current = current.and_then(|path| self.order().iter().position(|item| *item == path));
    }

    /// The items in the order they were made, whether or not they are shuffled.
    pub fn items(&self) -> &[Location] {
        &self.items
    }

    /// The items in the order they are shown and played in: the shuffled order while shuffling, else `items`.
    pub fn order(&self) -> &[Location] {
        self.shuffled.as_deref().unwrap_or(self.items.as_slice())
    }

    fn order_mut(&mut self) -> &mut Vec<Location> {
        self.shuffled.as_mut().unwrap_or(&mut self.items)
    }

    pub fn is_shuffled(&self) -> bool {
        self.shuffled.is_some()
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// The item last shown, if there is one.
    pub fn current_path(&self) -> Option<&Location> {
        self.current.and_then(|current| self.order().get(current))
    }

    pub fn contains(&self, path: &Location) -> bool {
        self.members.contains(path)
    }

    pub fn current(&self) -> Option<usize> {
        self.current
    }

    /// Marks the item `path` as played, if it is in the playlist. Returns whether that was the first time.
    pub fn mark_played(&mut self, path: &Location) -> bool {
        self.members.contains(path) && self.played.insert(path.clone())
    }

    /// Whether the item `path` has been played.
    pub fn is_played(&self, path: &Location) -> bool {
        self.played.contains(path)
    }

    /// Keeps the duration of the item `path`, in seconds, for showing and for saving with the playlist.
    pub fn set_duration(&mut self, path: &Location, seconds: f64) {
        if self.members.contains(path) && seconds.is_finite() && seconds >= 0.0 {
            self.durations.insert(path.clone(), seconds);
        }
    }

    /// The duration of the item `path` in seconds, if it is known.
    pub fn duration(&self, path: &Location) -> Option<f64> {
        self.durations.get(path).copied()
    }

    /// What the playlist's own file keeps of how it is being used, as indices into the made order: the shuffled order,
    /// which items have been played, and the item shown.
    pub(crate) fn state(&self) -> format::State {
        let positions: HashMap<&Location, usize> = self.items.iter().enumerate().map(|(index, item)| (item, index)).collect();
        let shuffled = self.shuffled.as_ref().map(|order| order.iter().filter_map(|item| positions.get(item).copied()).collect());
        let played = self.items.iter().enumerate().filter(|(_, item)| self.played.contains(*item)).map(|(index, _)| index).collect();
        let current = self.current_path().and_then(|path| positions.get(path).copied());
        format::State { shuffled, made: None, played, current }
    }

    /// What an exported file keeps of how the playlist is being used, as indices into the shown order it is written in:
    /// the made order when it is shuffled, and which items have been played.
    pub(crate) fn export_state(&self) -> format::State {
        let shown = self.order();
        let positions: HashMap<&Location, usize> = shown.iter().enumerate().map(|(index, item)| (item, index)).collect();
        let made = self.shuffled.as_ref().map(|_| self.items.iter().filter_map(|item| positions.get(item).copied()).collect());
        let played = shown.iter().enumerate().filter(|(_, item)| self.played.contains(*item)).map(|(index, _)| index).collect();
        format::State { shuffled: None, made, played, current: self.current }
    }

    /// Takes the shuffled order, played items and item shown a saved file holds, as indices into `saved`, the items it
    /// lists in their made order, or in their shown order when it also gives the made order. An order that does not hold
    /// each item exactly once is not used.
    pub(crate) fn apply_state(&mut self, state: format::State, saved: &[Location]) {
        let current = state.current.and_then(|index| saved.get(index)).cloned();
        let len = self.len();
        let mut resolved = |indices: Vec<usize>| {
            let mut seen = HashSet::new();
            let order: Vec<Location> = indices.into_iter().filter_map(|index| saved.get(index).cloned()).filter(|item| seen.insert(item.clone())).collect();
            (order.len() == len).then_some(order)
        };
        if len > 0 {
            if let Some(made) = state.made.and_then(&mut resolved) {
                // The file lists the shown order, so the made order puts the items back as they were before shuffling.
                // A file that lists an item twice is kept once, as it is when added.
                let mut seen = HashSet::new();
                let shown: Vec<Location> =
                    saved.iter().filter(|item| self.members.contains(*item)).filter(|item| seen.insert((*item).clone())).cloned().collect();
                self.items = made;
                self.members = self.items.iter().cloned().collect();
                self.shuffled = Some(shown);
            } else if let Some(shuffled) = state.shuffled.and_then(&mut resolved) {
                self.shuffled = Some(shuffled);
            }
        }
        self.played = state.played.into_iter().filter_map(|index| saved.get(index)).filter(|item| self.members.contains(*item)).cloned().collect();
        if let Some(current) = current {
            self.set_current_path(&current);
        }
    }

    /// Adds the paths not already there to the end of each order. Returns how many were added.
    pub fn add(&mut self, paths: impl IntoIterator<Item = Location>) -> usize {
        let before = self.items.len();
        for path in paths {
            if self.members.insert(path.clone()) {
                if let Some(shuffled) = self.shuffled.as_mut() {
                    shuffled.push(path.clone());
                }
                self.items.push(path);
            }
        }
        self.items.len() - before
    }

    /// Shuffles the order the list plays in, or goes back to the order the items were made in. Shuffling puts the item
    /// shown first, so it keeps playing.
    pub fn set_shuffled(&mut self, on: bool) {
        self.set_shuffled_with(on, random_source());
    }

    /// `set_shuffled`, with the random numbers from `next`, which gives a number below the bound it is passed.
    fn set_shuffled_with(&mut self, on: bool, next: impl FnMut(usize) -> usize) {
        let current = self.current_path().cloned();
        self.shuffled = on.then(|| {
            let shown = current.as_ref().and_then(|path| self.items.iter().position(|item| item == path));
            shuffle_order(&self.items, shown, next)
        });
        self.current = current.and_then(|path| self.order().iter().position(|item| *item == path));
    }

    /// Makes the playlist `paths`, starting again from the first.
    #[cfg(test)]
    pub fn replace(&mut self, paths: impl IntoIterator<Item = Location>) {
        self.clear();
        self.add(paths);
    }

    pub fn clear(&mut self) {
        crate::debug_log!("playlist-debug: model clear len={}", self.len());
        *self = Self::default();
    }

    /// Removes `paths`, and everything under those that are folders. Returns how many items went.
    pub fn remove_under(&mut self, paths: &[Location]) -> usize {
        crate::debug_log!("playlist-debug: model remove_under paths={} len={}", paths.len(), self.len());
        let paths: HashSet<&Location> = paths.iter().collect();
        self.retain(|item| !item.enclosing().any(|ancestor| paths.contains(&ancestor)))
    }

    /// Removes the item at `index` in `order`, if there is one. Returns whether there was.
    pub fn remove_at(&mut self, index: usize) -> bool {
        crate::debug_log!("playlist-debug: model remove_at index={index} len={}", self.len());
        let Some(path) = self.order().get(index).cloned() else { return false };
        self.retain(|item| *item != path) == 1
    }

    /// Keeps the items `keep` says to, in both orders, and returns how many went. If the current item goes, the one
    /// after it takes its place, or at the end the one before.
    fn retain(&mut self, keep: impl Fn(&Location) -> bool) -> usize {
        let total = self.len();
        let gone_before_current = self.current.map_or(0, |current| self.order().iter().take(current).filter(|item| !keep(item)).count());
        self.items.retain(|item| keep(item));
        if let Some(shuffled) = self.shuffled.as_mut() {
            shuffled.retain(|item| keep(item));
        }
        self.members = self.items.iter().cloned().collect();
        let members = &self.members;
        self.played.retain(|item| members.contains(item));
        self.titles.retain(|item, _| members.contains(item));
        self.durations.retain(|item, _| members.contains(item));
        let last = self.len().checked_sub(1);
        self.current = self.current.zip(last).map(|(current, last)| (current - gone_before_current).min(last));
        total - self.len()
    }

    /// Makes the item at `index` the current one, if there is one.
    pub fn set_current(&mut self, index: usize) {
        crate::debug_log!("playlist-debug: model set_current index={index} len={}", self.len());
        if index < self.len() {
            self.current = Some(index);
        }
    }

    /// Makes the item `path` the current one, if it is there. Returns whether that changed anything.
    pub fn set_current_path(&mut self, path: &Location) -> bool {
        let index = self.members.contains(path).then(|| self.order().iter().position(|item| item == path)).flatten();
        let changed = index.is_some() && index != self.current;
        if changed {
            self.current = index;
        }
        changed
    }

    /// Moves the item at `from` to the place of the one at `to`, in the order shown. The other order is left as it
    /// was. Returns whether it moved.
    pub fn move_item(&mut self, from: usize, to: usize) -> bool {
        crate::debug_log!("playlist-debug: model move_item from={from} to={to} len={} current={:?}", self.len(), self.current);
        if from == to || from >= self.len() || to >= self.len() {
            return false;
        }
        let order = self.order_mut();
        let item = order.remove(from);
        order.insert(to, item);
        self.current = self.current.map(|current| match current {
            current if current == from => to,
            current if from < current && current <= to => current - 1,
            current if to <= current && current < from => current + 1,
            current => current,
        });
        true
    }

    /// Moves the items at `indices`, in the order shown, together as a group, so they keep their order among themselves:
    /// each goes up or down past the item beside it that is not moving, or all go to the start or the end. Items of the
    /// group already at the edge stay there. The other order is left as it was, and the current item stays the same
    /// item. Returns whether anything moved.
    pub fn move_items(&mut self, indices: &[usize], shift: Shift) -> bool {
        let len = self.len();
        let mut chosen = vec![false; len];
        for &index in indices.iter().filter(|index| **index < len) {
            chosen[index] = true;
        }
        let current = self.current.and_then(|current| self.order().get(current).cloned());
        let order = self.order_mut();
        let before = order.clone();
        match shift {
            Shift::Up => {
                for at in 1..len {
                    if chosen[at] && !chosen[at - 1] {
                        order.swap(at - 1, at);
                        chosen.swap(at - 1, at);
                    }
                }
            }
            Shift::Down => {
                for at in (0..len.saturating_sub(1)).rev() {
                    if chosen[at] && !chosen[at + 1] {
                        order.swap(at, at + 1);
                        chosen.swap(at, at + 1);
                    }
                }
            }
            Shift::Start | Shift::End => {
                let (moving, staying): (Vec<_>, Vec<_>) = before.iter().cloned().zip(&chosen).partition(|(_, chosen)| **chosen);
                let (moving, staying) = (moving.into_iter().map(|(path, _)| path), staying.into_iter().map(|(path, _)| path));
                *order = if shift == Shift::Start { moving.chain(staying).collect() } else { staying.chain(moving).collect() };
            }
        }
        let moved = *order != before;
        self.current = current.and_then(|path| self.order().iter().position(|item| *item == path));
        moved
    }

    /// The item to go to from the current one, going round from one end to the other. With no current item, the first
    /// going forward and the last going back.
    pub fn step_index(&self, forward: bool) -> Option<usize> {
        let last = self.len().checked_sub(1)?;
        Some(match (self.current, forward) {
            (Some(current), true) if current < last => current + 1,
            (Some(current), false) if current > 0 => current - 1,
            (Some(_), true) | (None, true) => 0,
            (Some(_), false) | (None, false) => last,
        })
    }

    /// The item to start playing from: the one it was left on, or the first.
    pub fn resume_index(&self) -> Option<usize> {
        (!self.is_empty()).then(|| self.current.unwrap_or(0))
    }

    /// The text of the playlist's own file: an XSPF file of the items in the order they were made, each with its title,
    /// duration and how it has been used, and the playlist's shuffled order and item shown noted per item.
    fn to_saved_text(&self) -> String {
        let items: Vec<format::Item> = self.items.iter().map(|item| (item.clone(), self.title(item), self.duration(item))).collect();
        format::write(Format::Xspf, &items, &self.state())
    }

    /// The playlist a saved file holds.
    fn from_saved_bytes(bytes: &[u8], base: &Location) -> Self {
        let read = format::read(bytes, base);
        let saved = read.paths.clone();
        let mut playlist = Self::default();
        playlist.add_with_titles(read.paths.into_iter().zip(read.titles));
        for (path, duration) in saved.iter().zip(read.durations) {
            if let Some(seconds) = duration {
                playlist.set_duration(path, seconds);
            }
        }
        playlist.apply_state(read.state, &saved);
        playlist
    }
}

/// The order `items` is shuffled into, with `shown` (an index into `items`) first if there is one. `next(bound)` gives a
    /// number from 0 to `bound`, exclusive, and the rest are shuffled with it (Fisher–Yates).
    fn shuffle_order(items: &[Location], shown: Option<usize>, mut next: impl FnMut(usize) -> usize) -> Vec<Location> {
        let mut order = items.to_vec();
        let mut rest = 0;
        if let Some(shown) = shown.filter(|shown| *shown < order.len()) {
            order.swap(0, shown);
            rest = 1;
        }
        let tail = &mut order[rest..];
        for index in (1..tail.len()).rev() {
            let other = next(index + 1);
            tail.swap(index, other);
        }
        order
    }

    /// A source of numbers for shuffling. It is seeded from a hasher's random keys, which is enough to vary the order;
    /// it is not for anything that must be unpredictable.
    fn random_source() -> impl FnMut(usize) -> usize {
        let mut state = RandomState::new().build_hasher().finish();
        move |bound| {
            state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = state;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^= z >> 31;
            (z % bound as u64) as usize
        }
    }

thread_local! {
    static PLAYLIST: RefCell<Playlist> = RefCell::new(Playlist::default());
}

/// Runs `f` on the live playlist. Do not call `with` again inside `f`.
pub fn with<R>(f: impl FnOnce(&mut Playlist) -> R) -> R {
    PLAYLIST.with(|playlist| f(&mut playlist.borrow_mut()))
}

/// Whether `path` is in the live playlist.
pub fn contains(path: &Location) -> bool {
    with(|playlist| playlist.contains(path))
}

/// Whether `path` is an item the playlist can hold: a picture or a video, judged by its name. Anything else is left out,
/// so the viewer is never asked to show it.
pub fn is_playable(path: &Location) -> bool {
    path.file_name().is_some_and(|name| crate::fs::walk::is_media_name(&name.to_string_lossy()))
}

/// The playlist's own file: `playlist.xspf` beside the settings file. XSPF keeps a title, a duration and the app's own
/// metadata for each item, and has no limit on how many there are.
pub fn file() -> PathBuf {
    config_path().with_file_name("playlist.xspf")
}

/// The file the playlist was kept in before it was XSPF, which is read when there is no XSPF file yet.
fn legacy_file() -> PathBuf {
    config_path().with_file_name("playlist.m3u8")
}

/// Loads the playlist's own file, if there is one.
pub fn load() {
    let file = file();
    let legacy = legacy_file();
    let source = if file.exists() { file.clone() } else { legacy };
    let Ok(bytes) = std::fs::read(&source) else { return };
    let mut loaded = Playlist::from_saved_bytes(&bytes, &Location::local(source.parent().unwrap_or(Path::new("/"))));
    // Entries that are neither pictures nor videos are left out, as they are when they are added.
    let other: Vec<Location> = loaded.order().iter().filter(|path| !is_playable(path)).cloned().collect();
    loaded.remove_under(&other);
    with(|playlist| *playlist = loaded);
    // The next save writes XSPF, so an older M3U playlist is moved over now rather than waiting for a change.
    if source != file {
        let _ = save();
    }
}

/// Writes the playlist to its own file.
pub fn save() -> io::Result<()> {
    let text = with(|playlist| playlist.to_saved_text());
    let file = file();
    if let Some(parent) = file.parent() {
        std::fs::create_dir_all(parent)?;
    }
    crate::storage::atomic_file::write_with_mode(&file, text.as_bytes(), 0o600)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_group_moves_together_and_keeps_its_order() {
        let mut list = playlist(&["a", "b", "c", "d", "e"]);
        list.set_current(3);
        assert!(list.move_items(&[1, 3], Shift::Up));
        assert_eq!(list.order(), paths(&["b", "a", "d", "c", "e"]));
        assert_eq!(list.current_path(), Some(&Location::local("/d")), "the current item is still the same one");
        // The member already at the start stays, the rest go on up behind it.
        assert!(list.move_items(&[0, 2], Shift::Up));
        assert_eq!(list.order(), paths(&["b", "d", "a", "c", "e"]));
        assert!(!list.move_items(&[0, 1], Shift::Up), "a group at the start has nowhere to go");
        assert!(list.move_items(&[1, 4], Shift::Down));
        assert_eq!(list.order(), paths(&["b", "a", "d", "c", "e"]));
        assert!(list.move_items(&[3, 1], Shift::Start));
        assert_eq!(list.order(), paths(&["a", "c", "b", "d", "e"]));
        assert!(list.move_items(&[0, 2], Shift::End));
        assert_eq!(list.order(), paths(&["c", "d", "e", "a", "b"]));
        assert!(!list.move_items(&[3, 4], Shift::End));
    }

    fn paths(names: &[&str]) -> Vec<Location> {
        names.iter().map(|name| Location::local(format!("/{name}"))).collect()
    }

    fn playlist(names: &[&str]) -> Playlist {
        let mut playlist = Playlist::default();
        playlist.add(paths(names));
        playlist
    }

    #[test]
    fn adding_keeps_the_order_and_each_item_once() {
        let mut list = playlist(&["b", "a"]);
        assert_eq!(list.add(paths(&["c", "a", "c", "d"])), 2);
        assert_eq!(list.items(), paths(&["b", "a", "c", "d"]));
        assert!(list.contains(&crate::vfs::Location::local("/c")) && !list.contains(&crate::vfs::Location::local("/z")));
    }

    #[test]
    fn played_items_are_marked_until_they_leave_the_playlist() {
        let mut list = playlist(&["a", "b"]);
        assert!(!list.is_played(&crate::vfs::Location::local("/a")));
        assert!(list.mark_played(&crate::vfs::Location::local("/a")), "the first time marks it");
        assert!(!list.mark_played(&crate::vfs::Location::local("/a")), "marking it again changes nothing");
        assert!(list.is_played(&crate::vfs::Location::local("/a")) && !list.is_played(&crate::vfs::Location::local("/b")));
        assert!(!list.mark_played(&crate::vfs::Location::local("/outside")), "only playlist items are marked");
        list.remove_at(0);
        assert!(!list.is_played(&crate::vfs::Location::local("/a")), "a removed item is forgotten");
        assert_eq!(list.add(paths(&["a"])), 1);
        assert!(!list.is_played(&crate::vfs::Location::local("/a")), "and comes back unplayed");
    }

    #[test]
    fn removing_a_folder_removes_what_is_under_it_and_no_more() {
        let mut list = Playlist::default();
        list.add(["/a/one.png", "/a/sub/two.png", "/ab/three.png", "/four.png"].map(|text| Location::from_stored(&text)));
        assert_eq!(list.remove_under(&[crate::vfs::Location::local("/a")]), 2);
        assert_eq!(list.items(), ["/ab/three.png", "/four.png"].map(|text| Location::from_stored(&text)));
        assert!(!list.contains(&crate::vfs::Location::local("/a/one.png")), "removed items are forgotten");
        assert_eq!(list.add([Location::local("/a/one.png")]), 1, "so they can come back");
    }

    #[test]
    fn the_current_item_survives_removals_around_it() {
        let mut list = playlist(&["a", "b", "c", "d"]);
        list.set_current(2);
        list.remove_under(&paths(&["a"]));
        assert_eq!(list.current(), Some(1), "still c");
        list.remove_under(&paths(&["d"]));
        assert_eq!(list.current(), Some(1), "still c");
    }

    #[test]
    fn when_the_current_item_goes_the_next_takes_its_place() {
        let mut list = playlist(&["a", "b", "c"]);
        list.set_current(1);
        assert!(list.remove_at(1));
        assert_eq!(list.current(), Some(1), "c");
        assert!(list.remove_at(1));
        assert_eq!(list.current(), Some(0), "at the end, the one before");
        assert!(list.remove_at(0));
        assert_eq!(list.current(), None, "and nothing once it is empty");
        assert!(!list.remove_at(0));
    }

    #[test]
    fn the_current_item_follows_a_move() {
        let moved = |from, to, current| {
            let mut list = playlist(&["a", "b", "c", "d", "e"]);
            list.set_current(current);
            let shown = list.order()[current].clone();
            assert!(list.move_item(from, to));
            assert_eq!(list.order()[list.current().unwrap()], shown, "from {from} to {to} with {current} current");
        };
        for (from, to) in [(0, 4), (4, 0), (1, 3), (3, 1), (2, 3)] {
            for current in 0..5 {
                moved(from, to, current);
            }
        }
        let mut list = playlist(&["a", "b", "c"]);
        assert!(list.move_item(0, 2));
        assert_eq!(list.order(), paths(&["b", "c", "a"]));
        assert!(!list.move_item(1, 1) && !list.move_item(0, 3) && !list.move_item(3, 0));
    }

    #[test]
    fn stepping_goes_round_the_ends() {
        let mut list = playlist(&["a", "b", "c"]);
        assert_eq!((list.step_index(true), list.step_index(false)), (Some(0), Some(2)), "from nothing, the ends");
        list.set_current(0);
        assert_eq!((list.step_index(true), list.step_index(false)), (Some(1), Some(2)));
        list.set_current(2);
        assert_eq!((list.step_index(true), list.step_index(false)), (Some(0), Some(1)));
        assert_eq!(Playlist::default().step_index(true), None);
    }

    #[test]
    fn playing_resumes_where_it_was_left() {
        let mut list = playlist(&["a", "b"]);
        assert_eq!(list.resume_index(), Some(0));
        assert!(list.set_current_path(&crate::vfs::Location::local("/b")));
        assert!(!list.set_current_path(&crate::vfs::Location::local("/b")), "nothing changed");
        assert!(!list.set_current_path(&crate::vfs::Location::local("/z")), "not in the playlist");
        assert_eq!(list.resume_index(), Some(1));
        assert_eq!(Playlist::default().resume_index(), None);
    }

    #[test]
    fn replacing_starts_again() {
        let mut list = playlist(&["a", "b"]);
        list.set_current(1);
        list.replace(paths(&["c", "d", "c"]));
        assert_eq!(list.items(), paths(&["c", "d"]));
        assert_eq!(list.current(), None);
        assert!(!list.contains(&crate::vfs::Location::local("/a")));
    }

    #[test]
    fn the_saved_file_keeps_the_items_and_the_current_one() {
        let mut list = playlist(&["a b.png", "c.mp4", "d.png"]);
        list.set_current(1);
        let text = list.to_saved_text();
        assert!(text.starts_with("<?xml"), "{text}");
        assert!(text.contains("<current>true</current>"), "{text}");
        assert_eq!(Playlist::from_saved_bytes(text.as_bytes(), &crate::vfs::Location::local("/")), list);

        let unstarted = playlist(&["a"]);
        assert_eq!(Playlist::from_saved_bytes(unstarted.to_saved_text().as_bytes(), &crate::vfs::Location::local("/")), unstarted);
        assert_eq!(Playlist::from_saved_bytes(Playlist::default().to_saved_text().as_bytes(), &crate::vfs::Location::local("/")), Playlist::default());
        assert_eq!(Playlist::from_saved_bytes(b"#X-RSIMGV-CURRENT:9\n/a\n", &crate::vfs::Location::local("/")).current(), None, "out of range");
    }

    /// A deterministic source of numbers below each bound it is asked for.
    fn counting() -> impl FnMut(usize) -> usize {
        let mut calls = 0;
        move |bound| {
            calls += 1;
            (calls * 7) % bound
        }
    }

    #[test]
    fn shuffling_keeps_the_items_in_their_own_order() {
        let mut list = playlist(&["a", "b", "c", "d", "e"]);
        list.set_current(3);
        list.set_shuffled_with(true, counting());
        assert!(list.is_shuffled());
        assert_eq!(list.items(), paths(&["a", "b", "c", "d", "e"]), "the made order is untouched");
        let mut shown = list.order().to_vec();
        assert_eq!(shown[0], Location::local("/d"), "the item shown comes first");
        shown.sort();
        assert_eq!(shown, paths(&["a", "b", "c", "d", "e"]), "every item is there once");
        assert_eq!(list.current(), Some(0), "and it is still the one shown");
    }

    #[test]
    fn turning_shuffle_off_brings_back_the_made_order() {
        let mut list = playlist(&["a", "b", "c"]);
        list.set_shuffled_with(true, counting());
        list.set_shuffled(false);
        assert!(!list.is_shuffled());
        assert_eq!(list.order(), paths(&["a", "b", "c"]));
    }

    #[test]
    fn a_change_to_one_order_leaves_the_other_alone() {
        let mut list = playlist(&["a", "b", "c"]);
        list.set_shuffled_with(true, counting());
        let shuffled = list.order().to_vec();
        assert!(list.move_item(0, 2));
        assert_ne!(list.order(), shuffled.as_slice());
        assert_eq!(list.items(), paths(&["a", "b", "c"]), "moving in the shuffled order does not move the made order");
        list.set_shuffled(false);
        assert_eq!(list.order(), paths(&["a", "b", "c"]));
    }

    #[test]
    fn adding_and_removing_change_both_orders() {
        let mut list = playlist(&["a", "b", "c"]);
        list.set_shuffled_with(true, counting());
        assert_eq!(list.add(paths(&["d"])), 1);
        assert_eq!(list.order().last(), Some(&Location::local("/d")));
        let removed = list.order()[1].clone();
        assert!(list.remove_at(1));
        assert_eq!(list.len(), 3);
        list.set_shuffled(false);
        assert!(!list.contains(&removed), "gone from the made order too");
        assert_eq!(list.order(), paths(&["a", "b", "c", "d"]).into_iter().filter(|item| *item != removed).collect::<Vec<_>>());
    }

    #[test]
    fn stepping_follows_the_shuffled_order() {
        let mut list = playlist(&["a", "b", "c"]);
        list.set_shuffled_with(true, counting());
        let order = list.order().to_vec();
        list.set_current(0);
        assert_eq!(list.step_index(true), Some(1));
        assert_eq!(list.order()[1], order[1]);
        assert_eq!(list.current_path(), Some(&order[0]));
    }

    #[test]
    fn the_saved_file_keeps_both_orders_the_item_shown_and_the_played_items() {
        let mut list = playlist(&["a", "b", "c", "d"]);
        list.set_shuffled_with(true, counting());
        list.set_current_path(&crate::vfs::Location::local("/c"));
        list.mark_played(&crate::vfs::Location::local("/b"));
        list.mark_played(&crate::vfs::Location::local("/d"));
        list.set_duration(&crate::vfs::Location::local("/b"), 42.0);
        let text = list.to_saved_text();
        assert!(text.contains("<shuffle-index>"), "{text}");
        assert!(text.contains("<played>true</played>"), "{text}");
        assert!(text.contains("<current>true</current>"), "{text}");
        assert!(text.contains("<duration>42000</duration>"), "{text}");
        let loaded = Playlist::from_saved_bytes(text.as_bytes(), &crate::vfs::Location::local("/"));
        assert_eq!(loaded.items(), list.items());
        assert_eq!(loaded.order(), list.order());
        assert_eq!(loaded.current_path(), Some(&Location::local("/c")));
        assert_eq!(loaded.duration(&crate::vfs::Location::local("/b")), Some(42.0));
        assert_eq!(loaded, list, "the played items come back too");
    }

    #[test]
    fn a_played_index_that_is_not_there_is_left_out() {
        let text = "#EXTM3U\n#X-RSIMGV-PLAYED:0,9\n/a\n/b\n";
        let loaded = Playlist::from_saved_bytes(text.as_bytes(), &crate::vfs::Location::local("/"));
        assert!(loaded.is_played(&crate::vfs::Location::local("/a")));
        assert!(!loaded.is_played(&crate::vfs::Location::local("/b")));
    }

    #[test]
    fn an_exported_playlist_keeps_both_orders_and_the_played_items() {
        let mut list = playlist(&["a", "b", "c", "d"]);
        list.set_shuffled_with(true, counting());
        list.mark_played(&crate::vfs::Location::local("/a"));
        list.mark_played(&crate::vfs::Location::local("/c"));
        let entries: Vec<format::Item> = list.order().iter().map(|item| (item.clone(), list.title(item), list.duration(item))).collect();
        let text = format::write(Format::M3u, &entries, &list.export_state());
        let loaded = Playlist::from_saved_bytes(text.as_bytes(), &crate::vfs::Location::local("/"));
        assert_eq!(loaded.items(), list.items(), "the made order is kept");
        assert_eq!(loaded.order(), list.order(), "and the shuffled order");
        assert_eq!(loaded, list, "and the played items");
    }

    #[test]
    fn a_shuffled_order_that_does_not_fit_the_items_is_dropped() {
        let text = "#EXTM3U\n#X-RSIMGV-SHUFFLE:0,0,1\n/a\n/b\n/c\n";
        let loaded = Playlist::from_saved_bytes(text.as_bytes(), &crate::vfs::Location::local("/"));
        assert!(!loaded.is_shuffled());
        assert_eq!(loaded.order(), paths(&["a", "b", "c"]));
    }

    #[test]
    fn shuffle_order_is_a_permutation_that_starts_with_the_shown_item() {
        let items = paths(&["a", "b", "c", "d", "e", "f"]);
        let mut random = random_source();
        for shown in [None, Some(0), Some(5)] {
            let order = shuffle_order(&items, shown, &mut random);
            let mut sorted = order.clone();
            sorted.sort();
            assert_eq!(sorted, items);
            if let Some(shown) = shown {
                assert_eq!(order[0], items[shown]);
            }
        }
    }

    #[test]
    fn a_title_is_kept_until_it_is_cleared() {
        let mut list = Playlist::default();
        list.add(paths(&["a"]));
        assert_eq!(list.title(&crate::vfs::Location::local("/a")), "a", "the file name until one is given");
        list.set_title(&crate::vfs::Location::local("/a"), "  Sunset  ");
        assert_eq!(list.title(&crate::vfs::Location::local("/a")), "Sunset");
        list.set_title(&crate::vfs::Location::local("/a"), "   ");
        assert_eq!(list.title(&crate::vfs::Location::local("/a")), "a", "an empty title takes the file name back");
    }

    #[test]
    fn a_removed_item_comes_back_with_its_file_name_and_no_duration() {
        let mut list = playlist(&["a", "b"]);
        list.set_title(&Location::local("/b"), "Second");
        list.set_duration(&Location::local("/b"), 12.0);
        assert!(list.remove_at(1));
        assert_eq!(list.custom_title(&Location::local("/b")), None, "its title goes with it");
        assert_eq!(list.add(paths(&["b"])), 1);
        assert_eq!(list.title(&Location::local("/b")), "b", "the file name again, not the old title");
        assert_eq!(list.duration(&Location::local("/b")), None);
        assert_eq!(list, playlist(&["a", "b"]), "it is the fresh playlist again, durations included");
        // A title cannot be given before the item is there to hold it.
        list.set_title(&Location::local("/outside"), "Nope");
        assert_eq!(list.custom_title(&Location::local("/outside")), None);
        list.add(paths(&["outside"]));
        assert_eq!(list.title(&Location::local("/outside")), "outside");
    }

    #[test]
    fn sorting_changes_the_order_shown_both_ways() {
        let mut list = Playlist::default();
        list.add(paths(&["c", "a", "b"]));
        list.sort_shown_by(|path| path.clone(), false);
        assert_eq!(list.order(), paths(&["a", "b", "c"]));
        list.sort_shown_by(|path| path.clone(), true);
        assert_eq!(list.order(), paths(&["c", "b", "a"]));
    }

    #[test]
    fn sorting_while_shuffled_leaves_the_made_order() {
        let mut list = Playlist::default();
        list.add(paths(&["c", "a", "b"]));
        list.set_shuffled(true);
        let made = list.items().to_vec();
        list.sort_shown_by(|path| path.clone(), false);
        assert_eq!(list.order(), paths(&["a", "b", "c"]));
        assert_eq!(list.items(), made.as_slice());
    }

    #[test]
    fn titles_are_saved_with_the_playlist() {
        let mut list = Playlist::default();
        list.add(paths(&["a", "b"]));
        list.set_title(&crate::vfs::Location::local("/b"), "Second");
        let loaded = Playlist::from_saved_bytes(list.to_saved_text().as_bytes(), &crate::vfs::Location::local("/"));
        assert_eq!(loaded.title(&crate::vfs::Location::local("/b")), "Second");
        assert_eq!(loaded.title(&crate::vfs::Location::local("/a")), "a");
    }
}
