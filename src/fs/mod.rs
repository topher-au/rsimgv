pub mod caches;
pub mod folder_sort;
mod changes;
mod entry;
mod monitor;
mod node;
mod sort;
mod store;
pub mod metadata;
pub mod properties;
pub mod thumbnail;
pub mod walk;

pub use entry::FileEntry;
pub use node::FsNode;
pub use sort::natural_cmp;
pub use store::{FileStore, ListingChange, Reading, Watching};

use crate::vfs::{self, Location};

/// Whether `location` is a folder, as far as can be told without waiting: a local path is looked at, and anything else
/// is known from its folder's listing, if that is listed. The root of a filesystem or a container is a folder. `None`
/// if it is not known, or there is nothing there.
pub fn known_dir(location: &Location) -> Option<bool> {
    if let Some(path) = location.as_local_path() {
        return std::fs::metadata(path).ok().map(|metadata| metadata.is_dir());
    }
    if location.parent().is_none() || location.split_container().is_some_and(|(_, inner)| inner.is_empty()) {
        return Some(true);
    }
    FileStore::shared().peek(location).map(|entry| entry.is_dir())
}

/// The title another system is known to give the file at `location`, where one was looked up or the file's
/// folder has been listed and its entry carries one: `Some(None)` where it was asked and there is none, and
/// `None` where it has not been asked yet.
pub fn remote_title(location: &Location) -> Option<Option<String>> {
    if let Some(title) = vfs::cached_remote_title(location) {
        return Some(title);
    }
    let title = FileStore::shared().peek(location).and_then(|entry| entry.title())?;
    vfs::set_cached_remote_title(location, Some(title.clone()));
    Some(Some(title))
}

/// The inside of the file at `location`, if it is a file that opens as a folder.
pub fn container_of(location: &Location) -> Option<Location> {
    if known_dir(location) == Some(true) {
        return None;
    }
    let content_type = FileStore::shared().peek(location).map(|entry| entry.content_type()).unwrap_or_else(|| {
        gtk::gio::content_type_guess(Some(std::path::Path::new(&location.name())), None::<&[u8]>).0.to_string()
    });
    vfs::container_for(location, Some(&content_type))
}
