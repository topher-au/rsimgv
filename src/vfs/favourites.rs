//! The favourites folder: one folder, `favourites:///`, that lists every favourite file. Each entry stands for a file
//! somewhere else and is read through that file's own provider.
//!
//! An entry is named like the file it stands for, with a hash of the file's location before the extension
//! (`photo~0123456789abcdef.jpg`), so two favourites with the same name in different folders have different names
//! here. The name shown is the file's own. Entries written before the hash was widened carry only its low 32 bits
//! (`photo~89abcdef.jpg`); those still resolve, though new listings use the wide hash.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

use gtk::gio::prelude::CancellableExt;
use xxhash_rust::xxh3::xxh3_64;

use super::{blocking, Cancel, Capabilities, FileKind, Location, Metadata, Mount, Provider, ReadSeek, VfsError};
use crate::storage::favourites::Favourites;

/// The scheme of the favourites folder.
pub const FAVOURITES_SCHEME: &str = "favourites";

/// The root of the favourites folder.
fn root() -> Location {
    Location::from_uri("favourites:///").expect("the favourites root is a location")
}

/// The place the sidebar offers.
pub fn mount() -> Mount {
    Mount { label: "Favourites".to_owned(), root: root(), icon: Some("emblem-favorite-symbolic".to_owned()) }
}

/// The name of the entry that stands for the file at `file`, with `hash` (in hex) before its extension.
fn named(file: &Location, hash: &str) -> OsString {
    let name = file.file_name().unwrap_or_default();
    let path = Path::new(&name);
    let mut entry = path.file_stem().map(OsStr::to_os_string).unwrap_or_default();
    entry.push(format!("~{hash}"));
    if let Some(extension) = path.extension() {
        entry.push(".");
        entry.push(extension);
    }
    entry
}

/// The name of the entry that stands for the file at `file`: the full 64-bit hash of its location, so names collide
/// only with negligible probability.
fn entry_name(file: &Location) -> OsString {
    named(file, &format!("{:016x}", xxh3_64(file.uri().as_bytes())))
}

/// The name entries had before the hash was widened: its low 32 bits only. Entries already named this way (in
/// bookmarks and history, say) must keep resolving even though listings name entries with the wide hash now.
fn legacy_entry_name(file: &Location) -> OsString {
    named(file, &format!("{:08x}", xxh3_64(file.uri().as_bytes()) as u32))
}

/// The favourite among `files` whose entry is called `name`, trying the wide hash before the legacy narrow one.
fn find_entry<'a>(files: &'a [Location], name: &OsStr) -> Option<&'a Location> {
    files.iter().find(|file| entry_name(file).as_os_str() == name).or_else(|| files.iter().find(|file| legacy_entry_name(file).as_os_str() == name))
}

/// The favourite file the entry at `location` stands for. `None` if there is no such favourite, or `location` is not
/// an entry.
fn resolve(location: &Location) -> Option<Location> {
    let name = location.file_name().filter(|_| location.parent().as_ref() == Some(&root()))?;
    let files = Favourites::shared()?.all().ok()?;
    find_entry(&files, &name).cloned()
}

/// What `location` is a favourite as: the file an entry in the favourites folder stands for, or `location` itself.
pub fn target(location: &Location) -> Location {
    if location.scheme() == FAVOURITES_SCHEME {
        resolve(location).unwrap_or_else(|| location.clone())
    } else {
        location.clone()
    }
}

fn directory() -> Metadata {
    Metadata {
        name: OsString::from("Favourites"),
        display_name: "Favourites".to_owned(),
        kind: FileKind::Directory,
        icon_names: vec!["emblem-favorite-symbolic".to_owned()],
        ..Default::default()
    }
}

/// `file`'s metadata, as the entry that stands for it.
fn entry_of(file: &Location, mut metadata: Metadata) -> Metadata {
    metadata.display_name = file.name();
    metadata.name = entry_name(file);
    metadata.location = Some(file.clone());
    metadata
}

fn not_a_favourite() -> VfsError {
    VfsError::NotFound
}

pub struct FavouritesProvider;

impl Provider for FavouritesProvider {
    fn capabilities(&self) -> Capabilities {
        Capabilities::default()
    }

    fn list(&self, dir: &Location, cancel: &Cancel, batch: &mut dyn FnMut(Vec<Metadata>)) -> Result<(), VfsError> {
        if dir != &root() {
            return Err(VfsError::NotFound);
        }
        let favourites = Favourites::shared().ok_or_else(|| VfsError::Other("The favourites are unavailable".to_owned()))?;
        let files = favourites.all().map_err(|err| VfsError::Other(err.to_string()))?;
        let mut found = Vec::new();
        for file in files {
            if cancel.is_cancelled() {
                return Err(VfsError::Cancelled);
            }
            // A favourite whose file is gone, or on a place that is not mounted, is left out until it is back.
            match blocking::stat(&file) {
                Ok(metadata) if !metadata.is_dir() => found.push(entry_of(&file, metadata)),
                _ => {}
            }
        }
        batch(found);
        Ok(())
    }

    fn stat(&self, location: &Location) -> Result<Metadata, VfsError> {
        if location == &root() {
            return Ok(directory());
        }
        let file = resolve(location).ok_or_else(not_a_favourite)?;
        Ok(entry_of(&file, blocking::stat(&file)?))
    }

    fn details(&self, location: &Location) -> Result<Metadata, VfsError> {
        if location == &root() {
            return Ok(directory());
        }
        let file = resolve(location).ok_or_else(not_a_favourite)?;
        Ok(entry_of(&file, blocking::details(&file)?))
    }

    fn open(&self, location: &Location) -> Result<Box<dyn ReadSeek>, VfsError> {
        blocking::open(&resolve(location).ok_or_else(not_a_favourite)?)
    }

    fn local_path(&self, location: &Location) -> Option<PathBuf> {
        let file = resolve(location)?;
        blocking::provider_for(&file).ok()?.local_path(&file)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entries_carry_the_wide_hash_and_old_names_still_resolve() {
        let mut files = vec![Location::local("/a/photo.jpg"), Location::local("/b/photo.jpg")];
        let wide = entry_name(&files[0]);
        let legacy = legacy_entry_name(&files[0]);
        // The wide hash is 16 hex digits after the `~`; the legacy one was its low 32 bits, 8 digits, and is its tail.
        let wide_text = wide.to_string_lossy().into_owned();
        let legacy_text = legacy.to_string_lossy().into_owned();
        assert!(wide_text.starts_with("photo~") && wide_text.ends_with(".jpg"), "{wide_text}");
        let wide_hash = wide_text.trim_start_matches("photo~").trim_end_matches(".jpg");
        let legacy_hash = legacy_text.trim_start_matches("photo~").trim_end_matches(".jpg");
        assert_eq!((wide_hash.len(), legacy_hash.len()), (16, 8), "{wide_text} vs {legacy_text}");
        assert!(wide_hash.ends_with(legacy_hash), "the legacy hash is the wide one's low bits");
        assert_eq!(find_entry(&files, &wide).map(|file| file.uri()), Some(files[0].uri()), "the wide name finds its file");
        assert_eq!(find_entry(&files, &legacy).map(|file| file.uri()), Some(files[0].uri()), "and so does the legacy name");
        // Same favourite name in two folders: each entry name picks out its own file.
        assert_eq!(find_entry(&files, &entry_name(&files[1])).map(|file| file.uri()), Some(files[1].uri()));
        assert_eq!(find_entry(&files, OsStr::new("photo~0000000000000000.jpg")), None);
        files.clear();
        assert_eq!(find_entry(&files, &wide), None);
    }
}
