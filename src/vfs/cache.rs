//! Local copies of files that have no path of their own, for the programs and libraries that need one. The copies are
//! kept in the user's cache folder and the ones least recently used are deleted once they take too much room.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

use super::{Cancel, Location, Metadata, Provider, VfsError};

/// How many bytes of copies are kept. The newest copy is kept even if it alone is larger.
const MAX_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// The folder the copies are kept in.
pub fn folder() -> PathBuf {
    gtk::glib::user_cache_dir().join("rsimgv").join("vfs")
}

/// The name of the copy of the file at `location` as it is now: a changed file gets another.
fn copy_name(location: &Location, metadata: &Metadata) -> String {
    let key = format!("{}\n{}\n{}", location.uri(), metadata.modified.unwrap_or_default(), metadata.size);
    let hash = xxhash_rust::xxh3::xxh3_128(key.as_bytes());
    // The extension is kept, since some programs go by it.
    match location.extension().filter(|extension| extension.bytes().all(|byte| byte.is_ascii_alphanumeric())) {
        Some(extension) => format!("{hash:032x}.{extension}"),
        None => format!("{hash:032x}"),
    }
}

/// A path to the file at `location` in `folder`, copying it there unless it is there already.
pub fn materialise(
    provider: &dyn Provider,
    location: &Location,
    folder: &Path,
    cancel: &Cancel,
) -> Result<PathBuf, VfsError> {
    let metadata = provider.stat(location)?;
    if metadata.is_dir() {
        return Err(VfsError::Other("A folder cannot be copied".to_owned()));
    }
    let path = folder.join(copy_name(location, &metadata));
    if let Ok(copy) = std::fs::File::options().append(true).open(&path) {
        // Marks the copy as used now, which is what the order of deletion goes by.
        let _ = copy.set_modified(SystemTime::now());
        return Ok(path);
    }
    std::fs::create_dir_all(folder)?;
    static COPIES: AtomicU64 = AtomicU64::new(0);
    let temporary = folder.join(format!("partial.{}.{}", std::process::id(), COPIES.fetch_add(1, Ordering::Relaxed)));
    let copied = copy(provider, location, &temporary, cancel).and_then(|()| Ok(std::fs::rename(&temporary, &path)?));
    if let Err(err) = copied {
        let _ = std::fs::remove_file(&temporary);
        return Err(err);
    }
    trim(folder, &path, MAX_BYTES);
    Ok(path)
}

fn copy(provider: &dyn Provider, location: &Location, to: &Path, cancel: &Cancel) -> Result<(), VfsError> {
    use gtk::gio::prelude::CancellableExt;

    let mut from = provider.open(location)?;
    let mut to = std::fs::File::create(to)?;
    let mut buffer = vec![0; 256 * 1024];
    loop {
        if cancel.is_cancelled() {
            return Err(VfsError::Cancelled);
        }
        match from.read(&mut buffer) {
            Ok(0) => return Ok(()),
            Ok(read) => to.write_all(&buffer[..read])?,
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
            Err(err) => return Err(err.into()),
        }
    }
}

/// Deletes the least recently used copies in `folder` until they hold no more than `limit` bytes, never deleting
/// `keep`.
fn trim(folder: &Path, keep: &Path, limit: u64) {
    let Ok(read) = std::fs::read_dir(folder) else { return };
    let mut copies: Vec<(SystemTime, u64, PathBuf)> = read
        .flatten()
        // A copy still being written is another thread's.
        .filter(|entry| !entry.file_name().to_string_lossy().starts_with("partial."))
        .filter_map(|entry| {
            let metadata = entry.metadata().ok()?;
            Some((metadata.modified().ok()?, metadata.len(), entry.path()))
        })
        .collect();
    let mut total: u64 = copies.iter().map(|(_, size, _)| size).sum();
    copies.sort();
    for (_, size, path) in copies {
        if total <= limit {
            break;
        }
        if path != keep && std::fs::remove_file(&path).is_ok() {
            total -= size;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vfs::local::LocalProvider;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rsimgv-vfs-cache-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_file_is_copied_once_and_again_after_it_changes() {
        let dir = scratch("copy");
        let source = dir.join("a.png");
        let copies = dir.join("copies");
        std::fs::write(&source, b"first").unwrap();
        let location = Location::local(&source);
        let copy = materialise(&LocalProvider, &location, &copies, &Cancel::new()).unwrap();
        assert_eq!(std::fs::read(&copy).unwrap(), b"first");
        assert_eq!(copy.extension().unwrap(), "png");
        assert_eq!(materialise(&LocalProvider, &location, &copies, &Cancel::new()).unwrap(), copy);
        std::fs::write(&source, b"second, longer").unwrap();
        let newer = materialise(&LocalProvider, &location, &copies, &Cancel::new()).unwrap();
        assert_ne!(newer, copy);
        assert_eq!(std::fs::read(newer).unwrap(), b"second, longer");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_oldest_copies_go_first_and_the_kept_one_stays() {
        let dir = scratch("trim");
        for (index, name) in ["old", "middle", "new"].iter().enumerate() {
            let path = dir.join(name);
            std::fs::write(&path, [0; 10]).unwrap();
            let when = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1000 + index as u64);
            std::fs::File::options().append(true).open(&path).unwrap().set_modified(when).unwrap();
        }
        trim(&dir, &dir.join("old"), 20);
        assert!(dir.join("old").exists() && dir.join("new").exists());
        assert!(!dir.join("middle").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
