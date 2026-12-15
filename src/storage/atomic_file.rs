//! Writes files so that a crash, or a second writer at the same moment, never leaves one half-written.
//!
//! The temporary file sits beside its destination and is named
//! `<file-name>.<pid>.<counter>.tmp` (for example `settings.yaml.1234.7.tmp`).
//! That name is predictable, so a temporary file is always opened with
//! `create_new`: a pre-planted file or symlink at the predicted name is never
//! followed or truncated — the write retries with the next counter value
//! instead. A crash between creating the temporary file and renaming it can
//! orphan such a file; recognising it — the name ends in `.tmp` and its last
//! two dot-separated components are the decimal pid and counter — is the
//! pattern a later startup sweep (phase 9.9) should use, age-gated, to clean
//! those orphans up.

use std::ffi::{OsStr, OsString};
use std::io::{self, Write};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// How many `create_new` collisions (pre-planted or racing temporary files)
/// one write tolerates, each time retrying with a fresh counter value,
/// before giving up.
const MAX_TEMP_ATTEMPTS: u32 = 32;

static WRITES: AtomicU64 = AtomicU64::new(0);

/// Writes `data` to `file` through a temporary file beside it, which is then renamed over it. The temporary name
/// is unique to this write, so two writes at once do not share one. The data is synced to disk before the rename, and
/// the directory is synced after it, so a crash keeps either the old file or the new one.
///
/// On unix an existing destination keeps its permission bits (a `0600` config file stays `0600`); a newly created
/// file gets the process umask default — callers writing private configuration should use [`write_with_mode`]
/// with `0o600` instead. If `file` is a symlink, one hop of it is resolved and the rename lands on its target,
/// preserving the link itself.
pub fn write(file: &Path, data: &[u8]) -> io::Result<()> {
    write_inner(file, data, None)
}

/// Like [`write`], but a newly created destination is given `mode` (unix permission bits, e.g. `0o600`; bits
/// outside `0o7777` are dropped) instead of the umask default. An existing destination's mode still wins and is
/// preserved, so passing `0o600` never loosens or tightens a file that is already there. `mode` is ignored on
/// non-unix platforms.
pub fn write_with_mode(file: &Path, data: &[u8], mode: u32) -> io::Result<()> {
    write_inner(file, data, Some(mode))
}

fn write_inner(file: &Path, data: &[u8], create_mode: Option<u32>) -> io::Result<()> {
    let destination = resolve_destination(file)?;
    let name = destination.file_name().ok_or(io::ErrorKind::InvalidInput)?;
    // Existing destination's bits win; `create_mode` only applies to a file being created.
    let effective_mode = existing_mode(&destination).or(create_mode);

    for _attempt in 0..MAX_TEMP_ATTEMPTS {
        let counter = WRITES.fetch_add(1, Ordering::Relaxed);
        let temporary = destination.with_file_name(temporary_name(name, counter));
        let mut handle = match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
        {
            Ok(handle) => handle,
            // Something (possibly planted) already has this name. It is not ours, so it is neither followed nor
            // removed; retry beside it with the next counter value.
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        };

        // We created `temporary`, so failures from here on do clean it up.
        let mut outcome: io::Result<()> = Ok(());
        #[cfg(unix)]
        if let Some(mode) = effective_mode {
            outcome = handle.set_permissions(PermissionsExt::from_mode(mode & 0o7777));
        }
        #[cfg(not(unix))]
        let _ = effective_mode;
        if outcome.is_ok() {
            outcome = handle.write_all(data).and_then(|()| handle.sync_all());
        }
        drop(handle);
        if let Err(err) = outcome.and_then(|()| std::fs::rename(&temporary, &destination)) {
            let _ = std::fs::remove_file(&temporary);
            return Err(err);
        }

        // The rename is already done, so a failure to sync the directory only means the rename may not survive a crash;
        // the write still succeeded.
        sync_parent(&destination);
        return Ok(());
    }

    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not create a temporary file beside the destination",
    ))
}

/// The path a rename should land on: `file` itself, or — when `file` is a symlink — the target of that one link
/// (resolved relative to the link's parent when the stored target is relative), so the link survives the write.
/// Exactly one hop is followed, so a symlink loop cannot spin this resolver; a link pointing at itself is
/// reported as an error instead of being replaced.
fn resolve_destination(file: &Path) -> io::Result<PathBuf> {
    let metadata = match std::fs::symlink_metadata(file) {
        Ok(metadata) => metadata,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(file.to_path_buf()),
        Err(err) => return Err(err),
    };
    if !metadata.file_type().is_symlink() {
        return Ok(file.to_path_buf());
    }

    let target = std::fs::read_link(file)?;
    let destination = if target.is_absolute() {
        target
    } else {
        match file.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent.join(&target),
            // The link sits in the working directory, so a relative target is already relative to its parent.
            _ => target,
        }
    };
    if destination.as_path() == file {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "atomic write destination is a symlink to itself",
        ));
    }
    Ok(destination)
}

/// The permission bits of an existing destination, on unix.
#[cfg(unix)]
fn existing_mode(destination: &Path) -> Option<u32> {
    std::fs::metadata(destination)
        .ok()
        .map(|metadata| metadata.permissions().mode() & 0o7777)
}

#[cfg(not(unix))]
fn existing_mode(_destination: &Path) -> Option<u32> {
    None
}

/// `<file-name>.<pid>.<counter>.tmp` — see the module documentation for the orphan pattern this creates.
fn temporary_name(file_name: &OsStr, counter: u64) -> OsString {
    let mut name = file_name.to_os_string();
    name.push(format!(".{}.{}.tmp", std::process::id(), counter));
    name
}

fn sync_parent(destination: &Path) {
    let parent = destination
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty());
    let parent = parent.unwrap_or_else(|| Path::new("."));
    if let Ok(directory) = std::fs::File::open(parent) {
        let _ = directory.sync_all();
    }
}

#[cfg(test)]
mod tests {
    use super::write;

    fn fresh_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("rsimgv-atomic-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn replaces_the_file_and_leaves_no_temporary_behind() {
        let dir = fresh_dir("replace");
        let file = dir.join("settings.yaml");
        write(&file, b"first").unwrap();
        write(&file, b"second").unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"second");
        let names: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(names, vec![std::ffi::OsString::from("settings.yaml")]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn temporary_name_matches_the_documented_orphan_pattern() {
        use super::temporary_name;
        use std::ffi::OsStr;

        // The convention a later startup sweep will use to recognise crash orphans: the name ends in `.tmp` and
        // its last two dot-separated components are decimal (pid, then counter).
        fn recognised_orphan(name: &str) -> bool {
            let Some(stem) = name.strip_suffix(".tmp") else {
                return false;
            };
            let mut components = stem.rsplit('.');
            let numeric =
                |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
            components.next().is_some_and(numeric) && components.next().is_some_and(numeric)
        }

        let name = temporary_name(OsStr::new("settings.yaml"), 7);
        assert_eq!(
            name,
            std::ffi::OsString::from(format!("settings.yaml.{}.7.tmp", std::process::id()))
        );
        assert!(recognised_orphan(name.to_str().unwrap()));
        assert!(!recognised_orphan("settings.yaml"));
        assert!(!recognised_orphan("settings.yaml.tmp"));
        assert!(!recognised_orphan("settings.yaml.x.7.tmp"));
    }

    #[cfg(unix)]
    #[test]
    fn preserves_an_existing_files_mode() {
        use super::write_with_mode;
        use std::os::unix::fs::PermissionsExt;

        let dir = fresh_dir("mode");
        let file = dir.join("settings.yaml");
        std::fs::write(&file, b"first").unwrap();
        std::fs::set_permissions(&file, PermissionsExt::from_mode(0o600)).unwrap();

        write(&file, b"second").unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"second");
        assert_eq!(
            std::fs::metadata(&file).unwrap().permissions().mode() & 0o7777,
            0o600
        );

        // An explicit creation mode never overrides the existing file's mode either.
        write_with_mode(&file, b"third", 0o644).unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"third");
        assert_eq!(
            std::fs::metadata(&file).unwrap().permissions().mode() & 0o7777,
            0o600
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn write_with_mode_creates_a_new_file_with_that_mode() {
        use super::write_with_mode;
        use std::os::unix::fs::PermissionsExt;

        let dir = fresh_dir("create-mode");
        let file = dir.join("config.json");

        write_with_mode(&file, b"{}", 0o600).unwrap();

        assert_eq!(std::fs::read(&file).unwrap(), b"{}");
        assert_eq!(
            std::fs::metadata(&file).unwrap().permissions().mode() & 0o7777,
            0o600
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn writing_through_a_symlink_updates_its_target_and_keeps_the_link() {
        let dir = fresh_dir("symlink");
        let target = dir.join("real.yaml");
        std::fs::write(&target, b"first").unwrap();
        let link = dir.join("link.yaml");
        // A relative target, resolved against the link's parent directory.
        std::os::unix::fs::symlink("real.yaml", &link).unwrap();

        write(&link, b"second").unwrap();

        assert!(std::fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(
            std::fs::read_link(&link).unwrap(),
            std::path::Path::new("real.yaml")
        );
        assert_eq!(std::fs::read(&target).unwrap(), b"second");
        assert_eq!(std::fs::read(&link).unwrap(), b"second");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_preplanted_temporary_symlink_is_never_followed() {
        use super::{temporary_name, WRITES};
        use std::sync::atomic::Ordering;

        let dir = fresh_dir("preplant");
        let file = dir.join("settings.yaml");
        write(&file, b"first").unwrap();
        let victim = dir.join("victim.txt");
        std::fs::write(&victim, b"victim").unwrap();

        // Plant symlinks at the next few predicted temporary names, pointing at the victim. (A range, so a
        // parallel test consuming one counter value in between cannot spoil the prediction.)
        let next = WRITES.load(Ordering::Relaxed);
        let planted: Vec<_> = (next..next + 4)
            .map(|counter| file.with_file_name(temporary_name(file.file_name().unwrap(), counter)))
            .collect();
        for path in &planted {
            std::os::unix::fs::symlink(&victim, path).unwrap();
        }

        write(&file, b"second").unwrap();

        assert_eq!(std::fs::read(&file).unwrap(), b"second");
        assert_eq!(std::fs::read(&victim).unwrap(), b"victim");
        // The collisions were not ours to clean up either.
        assert!(planted.iter().all(|path| std::fs::symlink_metadata(path)
            .unwrap()
            .file_type()
            .is_symlink()));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
