//! The favourites folder: one folder, `favourites:///`, that lists every favourite file. Each entry stands for a file
//! somewhere else and is read through that file's own provider.
//!
//! An entry is named like the file it stands for, with a short hash of the file's location before the extension
//! (`photo~1a2b3c4d.jpg`), so two favourites with the same name in different folders have different names here. The
//! name shown is the file's own.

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

/// The name of the entry that stands for the file at `file`.
fn entry_name(file: &Location) -> OsString {
    let hash = xxh3_64(file.uri().as_bytes()) as u32;
    let name = file.file_name().unwrap_or_default();
    let path = Path::new(&name);
    let mut entry = path.file_stem().map(OsStr::to_os_string).unwrap_or_default();
    entry.push(format!("~{hash:08x}"));
    if let Some(extension) = path.extension() {
        entry.push(".");
        entry.push(extension);
    }
    entry
}

/// The favourite file the entry at `location` stands for. `None` if there is no such favourite, or `location` is not
/// an entry.
fn resolve(location: &Location) -> Option<Location> {
    let name = location.file_name().filter(|_| location.parent().as_ref() == Some(&root()))?;
    Favourites::shared()?.all().ok()?.into_iter().find(|file| entry_name(file) == name)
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
