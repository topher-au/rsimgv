//! Settings kept for each file, such as where a video was left. They are found by the file's contents rather
//! than its path, so they follow a file that is moved or renamed.
//!
//! A file is known by its content hash (see `content_hash`), and its settings are one YAML file,
//! `file_settings/<first character>/<hash>.yaml` in the config directory, with every value at its root:
//!
//! ```yaml
//! position: 93.5
//! speed: 1.25
//! ```
//!
//! The viewer keeps a video's play position, speed, volume (`volume`, and `muted` if it was), output aspect ratio
//! (`aspect`) and a picture's or video's turn and mirror (`rotation` in degrees, and `mirrored`) here, and a picture's
//! fit mode, zoom and pan. The preferences choose which of these are kept.

use std::collections::HashSet;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use serde_yaml_ng::{Mapping, Value};
use xxhash_rust::xxh3::xxh3_128;

use crate::vfs::{blocking, Location};
use crate::settings::config_path;

use super::media_index::FileLock;

/// How many bytes are hashed from each end of the file, for the movie hash.
const CHUNK: u64 = 65536;

/// How many bytes are read at each sample from the middle of the file.
const SAMPLE: u64 = 65536;

/// How many samples are mixed into the content hash.
const ROUNDS: usize = 8;

/// The file's content hash, as 32 lowercase hex digits. It starts from the movie hash (see `movie_hash_of`), which
/// seeds an XXH3-128 state. Then up to `ROUNDS` samples of `SAMPLE` bytes from the middle of the file are mixed in,
/// each at an offset drawn from the state. An offset that was already sampled is redrawn after folding it into the
/// state. A file too small to hold one sample is hashed from its movie hash alone.
pub fn content_hash(location: &Location) -> std::io::Result<String> {
    Ok(content_hash_and_movie(location)?.0)
}

/// The content hash of the file at `location`, and its movie hash, which the content hash starts from. Both are read
/// once, because the movie hash covers the first and last chunks that the content hash would otherwise read again.
fn content_hash_and_movie(location: &Location) -> std::io::Result<(String, u64)> {
    let mut file = blocking::open(location).map_err(std::io::Error::other)?;
    let size = file.seek(SeekFrom::End(0))?;
    let movie = movie_hash_of(&mut file, size)?;
    let mut state = mix(&[&movie.to_le_bytes()]);
    // The sample offsets are CHUNK, CHUNK + SAMPLE, and so on up to the last one that ends before the final chunk.
    // A short file has fewer slots than rounds, and every one of its slots is sampled.
    let slots = size.checked_sub(2 * CHUNK + SAMPLE).map_or(0, |span| span / SAMPLE + 1);
    let mut seen = HashSet::new();
    for _ in 0..slots.min(ROUNDS as u64) {
        let mut offset = sample_offset(&state, slots);
        while !seen.insert(offset) {
            state = mix(&[&state, b"again", &offset.to_le_bytes()]);
            offset = sample_offset(&state, slots);
        }
        file.seek(SeekFrom::Start(offset))?;
        let mut sample = vec![0u8; SAMPLE as usize];
        file.read_exact(&mut sample)?;
        state = mix(&[&state, &offset.to_le_bytes(), &sample]);
    }
    Ok((format!("{:032x}", u128::from_be_bytes(state)), movie))
}

/// The movie hash of the file: its size plus every little-endian 64-bit word in its first and last 64 KiB, wrapping.
/// Each chunk is padded with zeros to 64 KiB, and a file shorter than that is hashed from the start twice, as the
/// reference implementation does.
fn movie_hash_of(file: &mut (impl Read + Seek + ?Sized), size: u64) -> std::io::Result<u64> {
    let mut hash = size;
    let mut chunk = vec![0u8; CHUNK as usize];
    for offset in [0, size.saturating_sub(CHUNK)] {
        file.seek(SeekFrom::Start(offset))?;
        chunk.fill(0);
        let mut filled = 0;
        while filled < chunk.len() {
            match file.read(&mut chunk[filled..])? {
                0 => break,
                read => filled += read,
            }
        }
        for word in chunk.chunks_exact(8) {
            hash = hash.wrapping_add(u64::from_le_bytes(word.try_into().expect("8 bytes")));
        }
    }
    Ok(hash)
}

/// The XXH3-128 digest of the parts, in canonical big-endian order.
fn mix(parts: &[&[u8]]) -> [u8; 16] {
    xxh3_128(&parts.concat()).to_be_bytes()
}

/// The offset of a sample: one of `slots` offsets, each a sample apart, chosen by the state's first eight bytes.
fn sample_offset(state: &[u8; 16], slots: u64) -> u64 {
    let draw = u64::from_le_bytes(state[..8].try_into().expect("8 bytes"));
    CHUNK + (draw % slots) * SAMPLE
}

/// Where the settings for the file with content hash `hash` are kept.
pub fn settings_file(hash: &str) -> PathBuf {
    let first = hash.chars().next().unwrap_or('0').to_string();
    config_path().with_file_name("file_settings").join(first).join(format!("{hash}.yaml"))
}

/// Moves the settings in `old` to `new`. With no settings under the new name the old file is renamed.
/// Otherwise the old keys that the new file lacks are folded into it, and the old file goes. The old names hold 16
/// hex digits and the new ones 32, so the two files are never the same. A failure is reported: the caller falls
/// back to reading whichever file is there, and the next open tries the move again.
fn migrate_file(old: &Path, new: &Path) -> std::io::Result<()> {
    if !old.exists() {
        return Ok(());
    }
    if !new.exists() {
        if let Some(parent) = new.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::rename(old, new)?;
        return Ok(());
    }
    let text = match std::fs::read_to_string(old) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err),
    };
    let old_values = serde_yaml_ng::from_str::<Value>(&text).ok().and_then(|value| value.as_mapping().cloned()).unwrap_or_default();
    // A new file that cannot be read is not merged into blindly: the error reaches `at_migrated`'s fallback,
    // which reads the new file as it is, and any later save refuses to overwrite it (see `save`).
    let mut merged = read_mapping(new)?;
    let before = merged.clone();
    for (key, value) in old_values {
        if !merged.contains_key(&key) {
            merged.insert(key, value);
        }
    }
    if merged != before {
        let text = serde_yaml_ng::to_string(&Value::Mapping(merged)).map_err(std::io::Error::other)?;
        crate::storage::atomic_file::write_with_mode(new, text.as_bytes(), 0o600)?;
    }
    match std::fs::remove_file(old) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

/// One file's settings, read from its settings file and written back on each change.
pub struct FileSettings {
    file: PathBuf,
    values: Mapping,
    /// The settings as the file last had them, from this read or write. The keys that differ from it are the ones
    /// this instance changed.
    base: Mapping,
}

impl FileSettings {
    /// The settings of the file at `location`. A file with none yet starts empty. `Err` if the file cannot be read.
    /// Settings kept under the old movie-hash name move to the content-hash name, so play positions survive the change.
    pub fn for_file(location: &Location) -> std::io::Result<Self> {
        let (hash, movie) = content_hash_and_movie(location)?;
        let file = settings_file(&hash);
        Ok(Self::at_migrated(settings_file(&format!("{movie:016x}")), file))
    }

    /// The settings at `new`, after moving the ones at `old` there. If the move fails and nothing is at `new` yet
    /// (the rename is the usual failure), the old file is read where it is instead, so the settings are still
    /// found; the move is tried again on the next open. If `new` is there, it is read: a merge that could not be
    /// finished still leaves the newer settings in it.
    fn at_migrated(old: PathBuf, new: PathBuf) -> Self {
        match migrate_file(&old, &new) {
            Ok(()) => Self::at(new),
            Err(err) if !new.exists() => {
                eprintln!("rsimgv: could not move {} to {} ({err}); reading the old file", old.display(), new.display());
                Self::at(old)
            }
            Err(err) => {
                eprintln!("rsimgv: could not finish moving {} to {} ({err}); reading the new file", old.display(), new.display());
                Self::at(new)
            }
        }
    }

    /// The settings kept in `file`. A missing file gives none. A file that cannot be read also gives none for
    /// now (the failure is logged), but it is not overwritten: `save` reads it again and refuses while it
    /// stays unreadable, so its settings survive until it is fixed by hand.
    fn at(file: PathBuf) -> Self {
        let values = match read_mapping(&file) {
            Ok(values) => values,
            Err(err) => {
                eprintln!("rsimgv: could not read {}: {err}", file.display());
                Mapping::new()
            }
        };
        Self { base: values.clone(), file, values }
    }

    /// The content hash the settings are kept under, which is also the file's key in other stores, such as the viewing
    /// history. It is the settings file's name without `.yaml`.
    pub fn hash(&self) -> Option<&str> {
        self.file.file_stem().and_then(|stem| stem.to_str())
    }

    /// Every setting saved for the file, as the YAML values are.
    pub fn values(&self) -> &Mapping {
        &self.values
    }

    /// The value of `key`, if it is set.
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.values.get(key)
    }

    pub fn get_f64(&self, key: &str) -> Option<f64> {
        self.get(key).and_then(Value::as_f64)
    }

    pub fn get_i64(&self, key: &str) -> Option<i64> {
        self.get(key).and_then(Value::as_i64)
    }

    pub fn get_bool(&self, key: &str) -> Option<bool> {
        self.get(key).and_then(Value::as_bool)
    }

    pub fn get_str(&self, key: &str) -> Option<&str> {
        self.get(key).and_then(Value::as_str)
    }

    /// Sets `key` to `value` and saves the settings.
    pub fn set(&mut self, key: &str, value: impl Into<Value>) -> std::io::Result<()> {
        self.values.insert(Value::String(key.to_owned()), value.into());
        self.save()
    }

    /// Sets each key to its value, or unsets it for `None`, then saves the settings once.
    pub fn apply<'a>(&mut self, changes: impl IntoIterator<Item = (&'a str, Option<Value>)>) -> std::io::Result<()> {
        let before = self.values.clone();
        for (key, value) in changes {
            match value {
                Some(value) => {
                    self.values.insert(Value::String(key.to_owned()), value);
                }
                None => {
                    self.values.remove(key);
                }
            }
        }
        if self.values == before {
            return Ok(());
        }
        self.save()
    }

    /// Unsets `key` and saves the settings. A file left with no settings is removed.
    pub fn remove(&mut self, key: &str) -> std::io::Result<()> {
        if self.values.remove(key).is_none() {
            return Ok(());
        }
        self.save()
    }

    /// Writes the settings through a temporary file, so a crash never leaves them half-written. With none left,
    /// the file is removed instead. Another window may have saved other keys of the file since this one read it, so
    /// only the keys this instance changed are written onto what the file holds now.
    ///
    /// The read-merge-write runs under a cross-process lock on `<file>.lock`, so another process saving the
    /// same file cannot interleave between the read and the write and lose (or be lost by) this save. A file
    /// that is on disk but cannot be read aborts the save with that error, leaving the file as it is, rather
    /// than being treated as empty and overwritten with only this instance's keys.
    fn save(&mut self) -> std::io::Result<()> {
        let _lock = FileLock::acquire(&self.file);
        let mut merged = read_mapping(&self.file)?;
        let keys: Vec<Value> = self.values.keys().chain(self.base.keys()).cloned().collect();
        for key in keys {
            if self.values.get(&key) == self.base.get(&key) {
                continue;
            }
            match self.values.get(&key) {
                Some(value) => {
                    merged.insert(key, value.clone());
                }
                None => {
                    merged.remove(&key);
                }
            }
        }
        self.values = merged.clone();
        self.base = merged.clone();
        if merged.is_empty() {
            return match std::fs::remove_file(&self.file) {
                Err(err) if err.kind() != std::io::ErrorKind::NotFound => Err(err),
                _ => Ok(()),
            };
        }
        if let Some(parent) = self.file.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let text = serde_yaml_ng::to_string(&Value::Mapping(merged)).map_err(std::io::Error::other)?;
        crate::storage::atomic_file::write_with_mode(&self.file, text.as_bytes(), 0o600)
    }
}

/// The mapping in the settings `file`. A missing file is an empty mapping, but a file that cannot be read,
/// does not parse as YAML, or whose top level is not a mapping is an error: a caller that is about to merge
/// and overwrite it must not mistake an unreadable file for an empty one and discard what it holds.
fn read_mapping(file: &Path) -> std::io::Result<Mapping> {
    let text = match std::fs::read_to_string(file) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Mapping::new()),
        Err(err) => return Err(err),
    };
    let value: Value = serde_yaml_ng::from_str(&text)
        .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err.to_string()))?;
    value.as_mapping().cloned().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("{} is not a mapping of settings", file.display()),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_save_keeps_the_keys_another_window_saved() {
        let file = std::env::temp_dir().join(format!("rsimgv-merge-{}", std::process::id())).join("ab.yaml");
        let mut first = FileSettings::at(file.clone());
        let mut second = FileSettings::at(file.clone());
        first.set("position", 12.5).unwrap();
        second.set("speed", 1.5).unwrap();
        let saved = FileSettings::at(file.clone());
        assert_eq!(saved.get_f64("position"), Some(12.5), "the other window's key is kept");
        assert_eq!(saved.get_f64("speed"), Some(1.5));
        let _ = std::fs::remove_dir_all(file.parent().unwrap());
    }

    /// Writes `data` to a temporary file, hashes it with `hash`, and removes the file.
    fn hashed<T>(name: &str, data: &[u8], hash: impl Fn(&Location) -> std::io::Result<T>) -> T {
        let path = std::env::temp_dir().join(format!("rsimgv-content-hash-{}-{name}", std::process::id()));
        std::fs::write(&path, data).unwrap();
        let hash = hash(&Location::local(&path)).unwrap();
        let _ = std::fs::remove_file(&path);
        hash
    }

    fn movie_hex(path: &Location) -> std::io::Result<String> {
        let mut file = std::fs::File::open(path.as_local_path().unwrap())?;
        let size = file.metadata()?.len();
        Ok(format!("{:016x}", movie_hash_of(&mut file, size)?))
    }

    #[test]
    fn movie_hashes_match_the_reference_implementation() {
        // The expected hashes are from the Python reference.
        assert_eq!(hashed("empty", b"", movie_hex), "0000000000000000");
        assert_eq!(hashed("short", b"hello world", movie_hex), "deee40ded9a1a3bf");
        let big: Vec<u8> = (0..200_000u32).map(|i| ((i * 7 + i / 3) % 256) as u8).collect();
        assert_eq!(hashed("big", &big, movie_hex), "b5345e8b0a374deb");
    }

    #[test]
    fn content_hashes_match_the_reference_implementation() {
        // The expected hashes are from the Python reference. The 1 MiB file has enough room for every sample, the
        // 500,000- and 200,000-byte files have room for fewer than that, and the tiny one gets none.
        let sampled: Vec<u8> = (0..1_048_576u32).map(|i| ((i * 7 + i / 3) % 256) as u8).collect();
        assert_eq!(hashed("content-sampled", &sampled, content_hash), "298066986b8c77949906f41c1ff35562");
        let short: Vec<u8> = (0..500_000u32).map(|i| ((i * 7 + i / 3) % 256) as u8).collect();
        assert_eq!(hashed("content-short", &short, content_hash), "451d1ba129fd6be04a84d6afe71ab7ce");
        let tiny: Vec<u8> = (0..200_000u32).map(|i| ((i * 7 + i / 3) % 256) as u8).collect();
        assert_eq!(hashed("content-tiny", &tiny, content_hash), "7e15106d564eebf110d7445a280dfa26");
        assert_eq!(hashed("content-none", b"hello world", content_hash), "03649688e5ae62c86767443494f2c847");
    }

    #[test]
    fn settings_are_kept_under_the_hash_characters() {
        let file = settings_file("b5345e8b0a374deb2f1c9d4e6a8b0c3d");
        assert!(file.ends_with("file_settings/b/b5345e8b0a374deb2f1c9d4e6a8b0c3d.yaml"));
    }

    #[test]
    fn settings_round_trip_and_an_empty_file_is_removed() {
        let file = std::env::temp_dir().join(format!("rsimgv-file-settings-{}", std::process::id())).join("a/ab.yaml");
        let mut settings = FileSettings::at(file.clone());
        settings.set("position", 93.5).unwrap();
        settings.set("note", "kept").unwrap();
        let loaded = FileSettings::at(file.clone());
        assert_eq!(loaded.get_f64("position"), Some(93.5));
        assert_eq!(loaded.get_str("note"), Some("kept"));
        settings.remove("position").unwrap();
        settings.remove("note").unwrap();
        assert!(!file.exists());
        let _ = std::fs::remove_dir_all(file.parent().unwrap().parent().unwrap());
    }

    /// A directory for one migration test, removed when the test ends.
    fn migration_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rsimgv-migrate-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn settings_under_the_old_name_move_to_the_new_one() {
        let dir = migration_dir("move");
        let (old, new) = (dir.join("old.yaml"), dir.join("sub").join("new.yaml"));
        std::fs::write(&old, "position: 93.5\n").unwrap();
        migrate_file(&old, &new).unwrap();
        assert!(!old.exists(), "the old file goes");
        assert_eq!(FileSettings::at(new.clone()).get_f64("position"), Some(93.5));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_old_file_is_left_alone_when_there_is_nothing_to_move() {
        let dir = migration_dir("nothing");
        let (old, new) = (dir.join("old.yaml"), dir.join("new.yaml"));
        migrate_file(&old, &new).unwrap();
        assert!(!new.exists(), "nothing is created");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn old_keys_join_new_ones_with_the_new_ones_winning() {
        let dir = migration_dir("merge");
        let (old, new) = (dir.join("old.yaml"), dir.join("new.yaml"));
        std::fs::write(&old, "position: 93.5\nspeed: 1.0\n").unwrap();
        std::fs::write(&new, "speed: 1.5\n").unwrap();
        migrate_file(&old, &new).unwrap();
        let merged = FileSettings::at(new);
        assert_eq!(merged.get_f64("position"), Some(93.5), "the old key joins");
        assert_eq!(merged.get_f64("speed"), Some(1.5), "the new value wins");
        assert!(!old.exists(), "the old file goes");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_unwritable_directory_still_gives_settings() {
        let dir = migration_dir("readonly");
        let (old, new) = (dir.join("old.yaml"), dir.join("sub").join("new.yaml"));
        std::fs::write(&old, "position: 93.5\n").unwrap();
        std::fs::create_dir_all(new.parent().unwrap()).unwrap();
        let permissions = std::fs::metadata(new.parent().unwrap()).unwrap().permissions();
        let mut readonly = permissions.clone();
        readonly.set_readonly(true);
        std::fs::set_permissions(new.parent().unwrap(), readonly).unwrap();
        // The move cannot be made, but opening the settings as `for_file` does still finds the old ones where
        // they are, contents and all.
        let loaded = FileSettings::at_migrated(old.clone(), new.clone());
        assert_eq!(loaded.get_f64("position"), Some(93.5), "the old settings are loaded, not just left on disk");
        assert!(old.exists(), "the old file is left where it is");
        assert!(!new.exists(), "nothing was moved into the unwritable directory");
        std::fs::set_permissions(new.parent().unwrap(), permissions).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_missing_file_is_empty_but_a_corrupt_one_is_an_error() {
        let dir = migration_dir("read-mapping");
        let missing = dir.join("missing.yaml");
        assert!(read_mapping(&missing).unwrap().is_empty(), "a missing file holds no settings");
        let corrupt = dir.join("corrupt.yaml");
        std::fs::write(&corrupt, "- not\n- a mapping\n").unwrap();
        assert!(read_mapping(&corrupt).is_err(), "a top level that is not a mapping is corrupt, not empty");
        std::fs::write(&corrupt, "position: [\n").unwrap();
        assert!(read_mapping(&corrupt).is_err(), "YAML that does not parse is corrupt, not empty");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_save_aborts_rather_than_overwrite_a_file_it_cannot_read() {
        let dir = migration_dir("corrupt-save");
        let file = dir.join("ab.yaml");
        let mut settings = FileSettings::at(file.clone());
        settings.set("position", 93.5).unwrap();
        // Another hand leaves the file unreadable: the next save must fail and leave it exactly as it is,
        // instead of treating it as empty and writing only this instance's keys over it.
        std::fs::write(&file, "position: [\n").unwrap();
        assert!(settings.set("speed", 1.5).is_err(), "the save is refused");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "position: [\n", "the unreadable file is untouched");
        // Once it parses again the same instance saves: the attempted key kept in memory joins the file's own.
        std::fs::write(&file, "position: 93.5\n").unwrap();
        settings.set("note", "kept").unwrap();
        let loaded = FileSettings::at(file.clone());
        assert_eq!(loaded.get_f64("position"), Some(93.5));
        assert_eq!(loaded.get_f64("speed"), Some(1.5), "the key whose save was refused is not lost");
        assert_eq!(loaded.get_str("note"), Some("kept"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
