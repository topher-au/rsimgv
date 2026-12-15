//! Local copies of files that have no path of their own, for the programs and libraries that need one. The copies are
//! kept in the user's cache folder and the ones least recently used are deleted once they take too much room.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, SystemTime};

use super::{Cancel, Location, Metadata, Provider, VfsError};

/// How many bytes of copies are kept. The newest copy is kept even if it alone is larger.
const MAX_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// How long a copy is left alone by trimming after it was last handed out. `materialise` stamps a copy as used
/// when it hands it out, and the caller uses the path straight away (a probe, a decode) — minutes, not the
/// seconds that takes — so a copy this young may still be in use by a running job and is never taken away.
const COPY_GRACE: Duration = Duration::from_secs(10 * 60);

/// The lock serialising copies to each destination, so two threads asked for the same copy at once make one copy
/// between them (the second finds it there when its turn comes) instead of copying the file twice. Entries leave
/// the map when their copy finishes, so it holds only destinations being copied right now.
static COPY_LOCKS: LazyLock<Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

fn copy_lock(path: &Path) -> Arc<Mutex<()>> {
    COPY_LOCKS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .entry(path.to_path_buf())
        .or_insert_with(|| Arc::new(Mutex::new(())))
        .clone()
}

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
    // A copy already there is handed straight out, stamped as used now — which is what the order of deletion and
    // the grace in `trim` go by.
    let there = |path: &Path| match std::fs::File::options().append(true).open(path) {
        Ok(copy) => {
            let _ = copy.set_modified(SystemTime::now());
            true
        }
        Err(_) => false,
    };
    if there(&path) {
        return Ok(path);
    }
    std::fs::create_dir_all(folder)?;
    // One copy to this destination at a time, looked for again under the lock: a thread that waited here while
    // another copied finds the copy there and does not copy the file a second time. Copies to other destinations
    // go ahead in parallel.
    let lock = copy_lock(&path);
    let made = {
        let _guard = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if there(&path) {
            Ok(path.clone())
        } else {
            static COPIES: AtomicU64 = AtomicU64::new(0);
            let temporary = folder.join(format!("partial.{}.{}", std::process::id(), COPIES.fetch_add(1, Ordering::Relaxed)));
            let copied = copy(provider, location, &temporary, cancel).and_then(|()| Ok(std::fs::rename(&temporary, &path)?));
            match copied {
                Ok(()) => {
                    trim(folder, &path, MAX_BYTES);
                    Ok(path.clone())
                }
                Err(err) => {
                    let _ = std::fs::remove_file(&temporary);
                    Err(err)
                }
            }
        }
    };
    // This copy is finished, so its lock need not be remembered. One taken meanwhile is a later copy's own and
    // stays; it rechecks for the copy under its lock either way, so a race here at worst copies twice into the
    // same place by rename, as happened before.
    {
        let mut locks = COPY_LOCKS.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if locks.get(&path).is_some_and(|held| Arc::ptr_eq(held, &lock)) {
            locks.remove(&path);
        }
    }
    made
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
/// `keep` — or a copy handed out within `COPY_GRACE`, which a running job may still be reading through the path
/// it was given (the copies left over then simply wait for a later trim, when they are no longer young).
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
    let grace = SystemTime::now().checked_sub(COPY_GRACE);
    for (modified, size, path) in copies {
        if total <= limit {
            break;
        }
        if grace.is_some_and(|grace| modified > grace) {
            continue;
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

    #[test]
    fn trim_leaves_a_recently_handed_out_copy_even_past_the_limit() {
        let dir = scratch("grace");
        let old = dir.join("old");
        let fresh = dir.join("fresh");
        for path in [&old, &fresh] {
            std::fs::write(path, [0; 10]).unwrap();
        }
        let ancient = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1000);
        std::fs::File::options().append(true).open(&old).unwrap().set_modified(ancient).unwrap();
        std::fs::File::options().append(true).open(&fresh).unwrap().set_modified(SystemTime::now()).unwrap();

        // Past the limit even after the old copy goes: the fresh one stays, because handing it out stamped it
        // now and a job may still be using it. It goes at a later trim, once it is no longer young.
        trim(&dir, &dir.join("keep"), 5);
        assert!(!old.exists());
        assert!(fresh.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn copies_of_the_same_file_at_once_all_land() {
        let dir = scratch("at-once");
        let source = dir.join("a.png");
        let contents = vec![7u8; 1_000_000];
        std::fs::write(&source, &contents).unwrap();
        let location = Location::local(&source);
        let copies = dir.join("copies");

        let handed_out: Vec<PathBuf> = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..4)
                .map(|_| {
                    let (location, copies) = (location.clone(), copies.clone());
                    scope.spawn(move || materialise(&LocalProvider, &location, &copies, &Cancel::new()))
                })
                .collect();
            handles.into_iter().map(|handle| handle.join().unwrap().unwrap()).collect()
        });

        assert!(handed_out.iter().all(|path| path == &handed_out[0]), "one copy for the file");
        assert_eq!(std::fs::read(&handed_out[0]).unwrap(), contents);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
