//! The index: a SQLite database of the pictures and videos that have been read, and of how they have been watched. Each
//! file has a row in `file`, with its path, modification time and size, the metadata derived from its probe, and its
//! content hash and file type. Its `ffprobe` output is a tree, kept in `probe_node`: a row for each dict, list and value,
//! linked to the row above it, so any key at any depth can be searched for. Each key's name and each string value is kept
//! once, in `probe_word`, and the nodes refer to it by its id. It is the only store that can search across files, and it
//! is where metadata is always kept.
//!
//! The viewing history is a table of its own, `watch`, keyed by content hash so it survives a file being moved or
//! renamed. It is not a cache: rebuilding the metadata leaves it as it is.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::Context;
use rusqlite::types::{FromSql, FromSqlError, FromSqlResult, ToSql, ToSqlOutput, Value as SqlValue, ValueRef};
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde_json::Value;

use super::metadata_store::{MetadataStore, Stored};
use crate::fs::metadata::MediaMetadata;
use crate::mpv::framing::CropRect;
use crate::vfs::{blocking, Location};
use crate::search::query::{matches_all, Facts, Token};

/// The version of the database's layout, kept in `PRAGMA user_version`.
const VERSION: i64 = 15;

/// The most heat buckets `heat` will materialise for one file. The write path (`record_heat`, fed by
/// `watch_history::heat_parts`) makes about 200 parts of 5 to 30 seconds, so 100,000 parts is a month-long
/// recording at the longest part; a bucket past the cap is corrupt, and must not size an allocation.
const MAX_HEAT_BUCKETS: usize = 100_000;

/// Deletes probe words no probe node refers to any more, as a key or as a string value.
const DELETE_ORPHAN_PROBE_WORDS: &str = "
    DELETE FROM probe_word WHERE id NOT IN (
        SELECT key_id FROM probe_node WHERE key_id IS NOT NULL
        UNION
        SELECT value FROM probe_node WHERE kind = 2 AND value IS NOT NULL
    )";

/// Collects the probe words `DELETE_ORPHAN_PROBE_WORDS` deletes.
fn delete_orphan_probe_words(connection: &Connection) -> rusqlite::Result<()> {
    connection.execute(DELETE_ORPHAN_PROBE_WORDS, [])?;
    Ok(())
}

/// A cross-process lock on the file `<file>.lock` beside `file`, held by this guard until it is dropped.
///
/// The YAML stores that several processes can write at once (the settings backend, per-file settings and the
/// folder sorts) hold this around their load→merge→save section, with any process-local mutex taken inside it,
/// so two writers cannot read the same starting document and lose each other's changes. The lock file itself is
/// left behind afterwards: unlinking it while holding the lock would let another process open a fresh lock file
/// and lock that instead, defeating the serialisation.
///
/// If the lock file cannot be created or locked, the failure is logged and the guard proceeds *unlocked* rather
/// than failing every save over a lock file that cannot be made (for example beside a file in a directory that
/// has just become unwritable, where the write itself will report the real problem). The save then keeps the
/// best-effort behaviour from before this lock existed, instead of losing settings outright.
pub(crate) struct FileLock {
    // Held only for its drop, which closes the descriptor and so releases the lock.
    _file: Option<std::fs::File>,
}

impl FileLock {
    /// Locks `<file>.lock` exclusively, blocking until another process lets go. See the struct documentation
    /// for what happens when the lock cannot be taken.
    pub(crate) fn acquire(file: &Path) -> Self {
        #[cfg(unix)]
        return Self::acquire_unix(file);
        #[cfg(not(unix))]
        {
            let _ = file;
            Self { _file: None }
        }
    }

    #[cfg(unix)]
    fn acquire_unix(file: &Path) -> Self {
        use std::os::unix::fs::OpenOptionsExt;
        use std::os::unix::io::AsRawFd;

        let mut lock_name = file.as_os_str().to_os_string();
        lock_name.push(".lock");
        let lock_path = PathBuf::from(lock_name);
        if let Some(parent) = lock_path.parent().filter(|parent| !parent.as_os_str().is_empty()) {
            let _ = std::fs::create_dir_all(parent);
        }
        // The lock file sits beside private configuration, so it is made with the same narrow mode.
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).mode(0o600);
        let handle = match options.open(&lock_path) {
            Ok(handle) => handle,
            Err(err) => {
                eprintln!(
                    "rsimgv: could not open the lock file {} for {}, saving without the cross-process lock: {err}",
                    lock_path.display(),
                    file.display()
                );
                return Self { _file: None };
            }
        };
        // Dropping the handle closes its descriptor, which releases the lock; no explicit unlock is needed.
        if unsafe { libc::flock(handle.as_raw_fd(), libc::LOCK_EX) } != 0 {
            eprintln!(
                "rsimgv: could not lock {} for {}, saving without the cross-process lock: {}",
                lock_path.display(),
                file.display(),
                io::Error::last_os_error()
            );
            return Self { _file: None };
        }
        Self { _file: Some(handle) }
    }
}

const SCHEMA: &str = "
    CREATE TABLE file (
        id INTEGER PRIMARY KEY,
        path BLOB NOT NULL UNIQUE,
        mtime INTEGER NOT NULL,
        size INTEGER NOT NULL,
        hash TEXT,
        file_type TEXT,
        width INTEGER,
        height INTEGER,
        duration REAL,
        frame_rate REAL,
        codec TEXT,
        audio_codec TEXT,
        bit_rate INTEGER
    );
    CREATE TABLE probe_word (
        id INTEGER PRIMARY KEY,
        text TEXT NOT NULL UNIQUE
    );
    CREATE INDEX probe_word_search ON probe_word (text COLLATE NOCASE);
    CREATE TABLE probe_node (
        id INTEGER PRIMARY KEY,
        file_id INTEGER NOT NULL REFERENCES file (id) ON DELETE CASCADE,
        parent_id INTEGER REFERENCES probe_node (id) ON DELETE CASCADE,
        key_id INTEGER REFERENCES probe_word (id),
        kind INTEGER NOT NULL,
        value
    );
    CREATE INDEX probe_node_file ON probe_node (file_id);
    CREATE INDEX probe_node_parent ON probe_node (parent_id);
    CREATE INDEX probe_node_key_value ON probe_node (key_id, value COLLATE NOCASE);
    -- Each node with its file's path, its key's name and its value as text, for reading the index by hand. The
    -- search and lookups query the tables directly.
    CREATE VIEW probe_text AS
        SELECT probe_node.id, probe_node.file_id, file.path, probe_node.parent_id, probe_word.text AS key,
               probe_node.kind,
               CASE probe_node.kind
                   WHEN 2 THEN (SELECT text FROM probe_word WHERE id = probe_node.value)
                   ELSE probe_node.value
               END AS value
        FROM probe_node
        JOIN file ON file.id = probe_node.file_id
        LEFT JOIN probe_word ON probe_word.id = probe_node.key_id;
    -- Each scalar with its file's path, its name in the probe (`probe.streams[0].width`) and its value. A name is built
    -- from the root down. An array item's position is its place among its siblings, since they are recorded in order.
    CREATE VIEW probe_property AS
        WITH RECURSIVE
        step AS (
            SELECT probe_node.id, probe_node.file_id, probe_node.parent_id, probe_node.kind, probe_node.value,
                   CASE WHEN probe_node.key_id IS NOT NULL THEN '.' || probe_word.text
                        ELSE '[' || (ROW_NUMBER() OVER (PARTITION BY probe_node.parent_id ORDER BY probe_node.id) - 1) || ']'
                   END AS text
            FROM probe_node
            LEFT JOIN probe_word ON probe_word.id = probe_node.key_id
        ),
        name(id, file_id, kind, value, text) AS (
            SELECT id, file_id, kind, value, 'probe' FROM step WHERE parent_id IS NULL
            UNION ALL
            SELECT step.id, step.file_id, step.kind, step.value, name.text || step.text
            FROM step JOIN name ON step.parent_id = name.id
        )
        SELECT file.path AS file_path, name.text AS name,
               CASE name.kind
                   WHEN 2 THEN (SELECT text FROM probe_word WHERE id = name.value)
                   ELSE name.value
               END AS value
        FROM name
        JOIN file ON file.id = name.file_id
        WHERE name.kind NOT IN (0, 1);
";

/// The viewing history, the still frame chosen for each file and whether it is a favourite, which outlive the metadata. A file's history is not
/// dropped when its row is replaced or the layout changes. The history is keyed by content hash, so it follows a file
/// that is moved or renamed, and indexed by path so the browse view can look a file up without reading it to find its
/// hash. The thumbnail frame is keyed by path, which is what the thumbnail maker has.
const WATCH_SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS watch (
        hash TEXT PRIMARY KEY,
        path BLOB NOT NULL,
        views INTEGER NOT NULL DEFAULT 0,
        watched_seconds REAL NOT NULL DEFAULT 0,
        first_viewed INTEGER NOT NULL,
        last_viewed INTEGER NOT NULL
    );
    CREATE INDEX IF NOT EXISTS watch_last_viewed ON watch (last_viewed DESC);
    CREATE INDEX IF NOT EXISTS watch_path ON watch (path);
    -- One row for each view that counted, with when it was, so the history can be listed and shared with a server.
    CREATE TABLE IF NOT EXISTS play (
        hash TEXT NOT NULL,
        at INTEGER NOT NULL
    );
    CREATE INDEX IF NOT EXISTS play_hash ON play (hash, at);
    -- A file's rating from 1 to 100, as Stash scores it. A file with no row is not rated.
    CREATE TABLE IF NOT EXISTS rating (
        hash TEXT PRIMARY KEY,
        value INTEGER NOT NULL
    );
    -- The time spent watching each part of a video, in seconds, for each part of it that is `heat_length` seconds long.
    -- A part never watched has no row.
    CREATE TABLE IF NOT EXISTS heat (
        hash TEXT NOT NULL,
        bucket INTEGER NOT NULL,
        seconds REAL NOT NULL,
        PRIMARY KEY (hash, bucket)
    ) WITHOUT ROWID;
    -- How long each part of the video is that the file's `heat` rows are for. Rows with no length here are not used.
    CREATE TABLE IF NOT EXISTS heat_length (
        hash TEXT PRIMARY KEY,
        seconds REAL NOT NULL
    );
    CREATE TABLE IF NOT EXISTS thumbnail_frame (
        path BLOB PRIMARY KEY,
        frame INTEGER NOT NULL
    );
    CREATE TABLE IF NOT EXISTS video_crop (
        path BLOB PRIMARY KEY,
        width INTEGER NOT NULL,
        height INTEGER NOT NULL,
        left INTEGER NOT NULL,
        top INTEGER NOT NULL
    );
    CREATE TABLE IF NOT EXISTS favourite (
        path BLOB PRIMARY KEY
    );
    -- What another system, such as Stash, is known to say of a file, as it was last fetched: its title, tags,
    -- performers and rating, as JSON for the lists. A row with found = 0 means the server was asked and has no
    -- file that is this one, so it need not be asked again until the row goes stale. Kept between runs so files
    -- already asked about show what the server said at once, without asking again.
    CREATE TABLE IF NOT EXISTS remote_info (
        path BLOB PRIMARY KEY,
        found INTEGER NOT NULL,
        title TEXT,
        tags TEXT NOT NULL,
        performers TEXT NOT NULL,
        rating INTEGER,
        fetched_at INTEGER NOT NULL
    );
";

/// How a file has been watched: its views, the time spent watching it, and when it was first and last viewed.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WatchEntry {
    pub hash: String,
    pub path: Location,
    pub views: u64,
    /// The total time the file has been watched, in seconds, as measured while it was playing or shown.
    pub watched_seconds: f64,
    /// Unix seconds.
    pub first_viewed: i64,
    /// Unix seconds.
    pub last_viewed: i64,
}

/// What another system, such as Stash, was last fetched as saying of a file.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StoredRemote {
    /// Whether the server has a file that is this one at all.
    pub found: bool,
    pub title: Option<String>,
    pub tags: Vec<String>,
    pub performers: Vec<String>,
    /// From 1 to 100.
    pub rating: Option<u8>,
    /// When it was fetched, in seconds since the epoch.
    pub fetched_at: i64,
}

/// A `StoredRemote` from a `remote_info` row whose columns are found, title, tags, performers, rating and
/// fetched_at, in that order, starting at column `at` (1 where the path comes first, as in `remote_infos`).
fn stored_remote(row: &rusqlite::Row<'_>, at: usize) -> rusqlite::Result<StoredRemote> {
    let names = |index: usize| -> rusqlite::Result<Vec<String>> {
        let text: String = row.get(index)?;
        Ok(serde_json::from_str(&text).unwrap_or_default())
    };
    Ok(StoredRemote {
        found: row.get::<_, i64>(at)? != 0,
        title: row.get(at + 1)?,
        tags: names(at + 2)?,
        performers: names(at + 3)?,
        rating: row.get::<_, Option<i64>>(at + 4)?.map(|rating| rating.clamp(1, 100) as u8),
        fetched_at: row.get(at + 5)?,
    })
}

pub struct MediaIndex {
    connection: Connection,
}

impl MediaIndex {
    /// Where the index is: `media-index.sqlite3` in the user's data directory, or in `RSIMGV_DATA` when it is set. The
    /// viewing history is kept in it too.
    pub fn file() -> PathBuf {
        let root = std::env::var_os("RSIMGV_DATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| glib::user_data_dir().join("rsimgv"));
        root.join("media-index.sqlite3")
    }

    /// Opens the index in `file`, creating it if it does not exist. Several windows, or processes, may share it.
    ///
    /// A database made by a newer build (`user_version` above this build's [`VERSION`]) is refused rather than
    /// rebuilt, since rebuilding would drop history this build does not understand how to read back.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn open(file: &Path) -> anyhow::Result<Self> {
        Self::open_inner(file).map_err(|failure| match failure {
            OpenFailure::NewerVersion(message) => anyhow::anyhow!(message),
            OpenFailure::Other(err) => err,
        })
    }

    /// Opens the index, keeping a too-new database distinct from a transient failure: only the former may be
    /// cached by [`shared`], so the caller can decide whether to retry later.
    fn open_inner(file: &Path) -> Result<Self, OpenFailure> {
        if let Some(dir) = file.parent().filter(|dir| !dir.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir)
                .with_context(|| format!("creating {}", dir.display()))
                .map_err(OpenFailure::Other)?;
        }
        let mut connection =
            Connection::open(file).with_context(|| format!("opening {}", file.display())).map_err(OpenFailure::Other)?;
        // At least five seconds, so a writer in another process that is only migrating or saving does not make
        // this open (or a later write on the shared connection) fail with "database is locked".
        connection.busy_timeout(Duration::from_secs(5))?;
        connection.pragma_update(None, "journal_mode", "WAL")?;
        // WAL is durable enough with NORMAL, and each commit is cheaper than with FULL.
        connection.pragma_update(None, "synchronous", "NORMAL")?;
        // Deleting a file removes its probe too, which needs the foreign key to be enforced.
        connection.pragma_update(None, "foreign_keys", "ON")?;
        // The version check and any rebuild happen inside one IMMEDIATE transaction, so another process cannot
        // rebuild the metadata tables between the check and the replacement, or begin from a half-rebuilt
        // layout. VACUUM cannot run inside a transaction, so it waits for the commit below.
        let rebuilt = {
            let transaction = connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let version: i64 = transaction.query_row("PRAGMA user_version", [], |row| row.get(0))?;
            if version > VERSION {
                return Err(OpenFailure::NewerVersion(format!(
                    "the media index database {} is newer than this build (user_version {version} > {VERSION}); \
                     it was made by a newer rsimgv and was left unchanged",
                    file.display()
                )));
            }
            let rebuilt = version < VERSION;
            if rebuilt {
                // The metadata is a cache of what is read from the files, so an older layout is dropped. The files are read
                // again as they are needed, and recorded in the new layout. The viewing history is not metadata: it is kept.
                transaction.execute_batch(
                    "DROP VIEW IF EXISTS probe_property; DROP VIEW IF EXISTS probe_text; DROP TABLE IF EXISTS probe_node; DROP TABLE IF EXISTS probe_word; \
                     DROP TABLE IF EXISTS probe_key; \
                     DROP TABLE IF EXISTS file; DROP TABLE IF EXISTS probe_field; DROP TABLE IF EXISTS media;",
                )?;
                // Freed pages are given back to the file as they are freed, rather than kept for the next write. The setting
                // applies to a file only when it is rebuilt by the VACUUM after this transaction commits.
                transaction.pragma_update(None, "auto_vacuum", "INCREMENTAL")?;
                transaction.execute_batch(SCHEMA)?;
                transaction.pragma_update(None, "user_version", VERSION)?;
            }
            // The history table is made whatever the version, so it is there even when the metadata needs no rebuilding.
            transaction.execute_batch(WATCH_SCHEMA)?;
            transaction.commit()?;
            rebuilt
        };
        if rebuilt {
            connection.execute_batch("VACUUM")?;
        }
        delete_orphan_probe_words(&connection)?;
        connection.execute_batch("PRAGMA incremental_vacuum")?;
        Ok(Self { connection })
    }

    /// The paths of the files with a key called `key`, at any depth of the probe, whose value is `value` ignoring case.
    /// So `title` finds `format.tags.title` and `streams.0.tags.title` alike.
    // Nothing searches yet; the search bar will.
    #[allow(dead_code)]
    pub fn files_with_key(&self, key: &str, value: &str) -> rusqlite::Result<Vec<Location>> {
        // A string value is stored as the id of its word, and any other value as its own number, so the text is matched
        // as a word if the value is a string, and as a number if it reads as one.
        let number = value
            .parse::<i64>()
            .map(SqlValue::Integer)
            .or_else(|_| value.parse::<f64>().map(SqlValue::Real))
            .unwrap_or(SqlValue::Null);
        let mut statement = self.connection.prepare(
            "SELECT DISTINCT file.path FROM probe_node JOIN file ON file.id = probe_node.file_id
             WHERE probe_node.key_id IN (SELECT id FROM probe_word WHERE text = ?1 COLLATE NOCASE)
               AND ((probe_node.kind = ?2 AND probe_node.value IN
                        (SELECT id FROM probe_word WHERE text = ?3 COLLATE NOCASE))
                 OR (probe_node.kind <> ?2 AND probe_node.value IN (?4)))",
        )?;
        let rows = statement.query_map(params![key, Kind::String, value, number], |row| row.get::<_, Vec<u8>>(0))?;
        rows.map(|row| row.map(|bytes| Location::from_key_bytes(&bytes))).collect()
    }

    /// The probe recorded for the file at `path`, rebuilt from its rows, or `None` if there is none.
    // Nothing reads the probe back yet; the search reads the file's row.
    #[allow(dead_code)]
    pub fn probe_of(&self, path: &Location) -> rusqlite::Result<Option<Value>> {
        let root: Option<i64> = self
            .connection
            .query_row(
                "SELECT probe_node.id FROM probe_node JOIN file ON file.id = probe_node.file_id
                 WHERE file.path = ?1 AND probe_node.parent_id IS NULL",
                params![path.key_bytes()],
                |row| row.get(0),
            )
            .optional()?;
        root.map(|id| self.node_value(id)).transpose()
    }

    /// The value of the node `id`: its children rebuilt in the order they were recorded, or its scalar.
    fn node_value(&self, id: i64) -> rusqlite::Result<Value> {
        let (kind, stored): (Kind, SqlValue) = self.connection.query_row(
            "SELECT kind, value FROM probe_node WHERE id = ?1",
            params![id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let mut statement = self.connection.prepare(
            "SELECT probe_node.id, probe_word.text FROM probe_node
             LEFT JOIN probe_word ON probe_word.id = probe_node.key_id
             WHERE probe_node.parent_id = ?1 ORDER BY probe_node.id",
        )?;
        let children: Vec<(i64, Option<String>)> =
            statement.query_map(params![id], |row| Ok((row.get(0)?, row.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
        Ok(match kind {
            Kind::Object => Value::Object(
                children
                    .into_iter()
                    .map(|(child, key)| Ok((key.unwrap_or_default(), self.node_value(child)?)))
                    .collect::<rusqlite::Result<_>>()?,
            ),
            Kind::Array => Value::Array(
                children.into_iter().map(|(child, _)| self.node_value(child)).collect::<rusqlite::Result<_>>()?,
            ),
            Kind::String => Value::String(match stored {
                SqlValue::Integer(word) => self.connection.query_row(
                    "SELECT text FROM probe_word WHERE id = ?1",
                    params![word],
                    |row| row.get(0),
                )?,
                _ => String::new(),
            }),
            Kind::Bool => Value::Bool(matches!(stored, SqlValue::Integer(flag) if flag != 0)),
            Kind::Number => match stored {
                SqlValue::Integer(integer) => Value::from(integer),
                SqlValue::Real(real) => serde_json::Number::from_f64(real).map_or(Value::Null, Value::Number),
                _ => Value::Null,
            },
        })
    }
}

/// Why opening the index failed. A database newer than this build is the one failure worth caching: retrying
/// cannot succeed until the user runs that newer build (or removes the database), whereas every other failure
/// (a directory that does not exist yet, a busy or briefly unavailable file) may well clear on its own.
enum OpenFailure {
    /// The database's `user_version` is above this build's [`VERSION`], with the message to report it by.
    NewerVersion(String),
    /// Any other failure to open or migrate the database.
    Other(anyhow::Error),
}

impl From<rusqlite::Error> for OpenFailure {
    fn from(err: rusqlite::Error) -> Self {
        Self::Other(anyhow::Error::new(err))
    }
}

/// How long after a failed shared open before the next attempt is made. Asking again sooner returns `None`
/// at once, so a caller that probes the index on every file does not keep reopening a failing database.
const SHARED_RETRY_BACKOFF: Duration = Duration::from_secs(5);

/// What [`shared`] has cached: the one connection, a too-new database's refusal, and when the last open was
/// tried (so a transient failure is retried after [`SHARED_RETRY_BACKOFF`], not never, and not on every ask).
struct SharedCache {
    handle: Option<Arc<Mutex<MediaIndex>>>,
    newer_than_build: Option<String>,
    last_attempt: Option<Instant>,
}

static SHARED_INDEX: Mutex<SharedCache> = Mutex::new(SharedCache { handle: None, newer_than_build: None, last_attempt: None });

/// The media index of this app, opened and migrated once and shared by every subsystem that keeps state in it
/// (watch history, favourites, crops, thumbnail frames, remote info and the metadata store), so the app holds
/// a single SQLite connection instead of one per subsystem racing over the same file.
///
/// `None` when the database cannot be opened right now. A database newer than this build is refused for good,
/// with the reason logged once; any other failure is logged and retried on a later call, throttled to at most
/// one attempt every [`SHARED_RETRY_BACKOFF`], so a transient failure does not turn the index off for the
/// whole run.
pub fn shared() -> Option<Arc<Mutex<MediaIndex>>> {
    let mut cache = SHARED_INDEX.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    shared_with(&mut cache, &MediaIndex::file(), Instant::now())
}

/// [`shared`]'s opening step, over an explicit cache, file and moment, so the caching and throttling can be
/// tested without touching the one process-wide handle.
fn shared_with(cache: &mut SharedCache, file: &Path, now: Instant) -> Option<Arc<Mutex<MediaIndex>>> {
    if let Some(handle) = &cache.handle {
        return Some(handle.clone());
    }
    if cache.newer_than_build.is_some() {
        return None;
    }
    if cache.last_attempt.is_some_and(|attempt| now.saturating_duration_since(attempt) < SHARED_RETRY_BACKOFF) {
        return None;
    }
    cache.last_attempt = Some(now);
    match MediaIndex::open_inner(file) {
        Ok(index) => {
            let handle = Arc::new(Mutex::new(index));
            cache.handle = Some(handle.clone());
            Some(handle)
        }
        Err(OpenFailure::NewerVersion(message)) => {
            eprintln!("rsimgv: the media index is unavailable: {message}");
            cache.newer_than_build = Some(message);
            None
        }
        Err(OpenFailure::Other(err)) => {
            eprintln!("rsimgv: the media index cannot be opened and will be retried: {err:#}");
            None
        }
    }
}

/// What a probe node is. It is stored as its number, so the table does not repeat its name.
#[derive(Clone, Copy)]
enum Kind {
    Object = 0,
    Array = 1,
    String = 2,
    Number = 3,
    Bool = 4,
}

impl ToSql for Kind {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        Ok(ToSqlOutput::from(*self as i64))
    }
}

impl FromSql for Kind {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        match i64::column_result(value)? {
            0 => Ok(Kind::Object),
            1 => Ok(Kind::Array),
            2 => Ok(Kind::String),
            3 => Ok(Kind::Number),
            4 => Ok(Kind::Bool),
            code => Err(FromSqlError::OutOfRange(code)),
        }
    }
}

/// Where a node sits: the key it is under in an object, or its position in an array, and the node above it.
struct Slot<'a> {
    parent: Option<i64>,
    parent_label: &'a str,
    key: Option<&'a str>,
    position: Option<i64>,
}

/// A JSON number as an integer when it is one, otherwise as a real.
fn number_value(number: &serde_json::Number) -> SqlValue {
    number
        .as_i64()
        .map(SqlValue::Integer)
        .or_else(|| number.as_f64().map(SqlValue::Real))
        .unwrap_or(SqlValue::Null)
}

/// The id of the word `text`, which is a key's name or a string value. It is added the first time it is seen.
fn intern_word(transaction: &Transaction, text: &str) -> rusqlite::Result<i64> {
    transaction.query_row(
        "INSERT INTO probe_word (text) VALUES (?1) ON CONFLICT (text) DO UPDATE SET text = text RETURNING id",
        params![text],
        |row| row.get(0),
    )
}

/// Records the node for `value` under the file `file_id`, then its children, which are linked to it. The root has no
/// parent or key. A null is not recorded, as it says nothing. Each scalar is logged as it is recorded.
fn insert_node(transaction: &Transaction, file: &str, file_id: i64, slot: Slot, value: &Value) -> rusqlite::Result<()> {
    // A number or bool is stored as its own type, so a number is compared as one. A string is stored as the id of its
    // word, and is looked up again by that id.
    let (kind, stored, shown) = match value {
        Value::Null => return Ok(()),
        Value::Object(_) => (Kind::Object, SqlValue::Null, None),
        Value::Array(_) => (Kind::Array, SqlValue::Null, None),
        Value::String(text) => (Kind::String, SqlValue::Integer(intern_word(transaction, text)?), Some(text.clone())),
        Value::Number(number) => (Kind::Number, number_value(number), Some(number.to_string())),
        Value::Bool(flag) => (Kind::Bool, SqlValue::Integer(i64::from(*flag)), Some(flag.to_string())),
    };
    let key_id = slot.key.map(|key| intern_word(transaction, key)).transpose()?;
    transaction.execute(
        "INSERT INTO probe_node (file_id, parent_id, key_id, kind, value) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![file_id, slot.parent, key_id, kind, stored],
    )?;
    let id = transaction.last_insert_rowid();
    let label = slot.key.map_or_else(|| slot.position.map(|index| index.to_string()).unwrap_or_default(), str::to_owned);
    if let Some(text) = &shown {
        crate::debug_log!("index-update: {file} {label}={text},{}=[{label}={{{label}={text}}}]", slot.parent_label);
    }
    match value {
        Value::Object(map) => {
            for (child_key, child) in map {
                let slot = Slot { parent: Some(id), parent_label: &label, key: Some(child_key), position: None };
                insert_node(transaction, file, file_id, slot, child)?;
            }
        }
        Value::Array(items) => {
            for (index, child) in items.iter().enumerate() {
                let slot = Slot { parent: Some(id), parent_label: &label, key: None, position: Some(index as i64) };
                insert_node(transaction, file, file_id, slot, child)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// Records that the file with content hash `hash` was watched at `path`: one more view if `viewed`, and `seconds` more time.
impl MediaIndex {
    pub fn record_watch(&self, hash: &str, path: &Location, viewed: bool, seconds: f64) -> rusqlite::Result<()> {
        let seconds = seconds.max(0.0);
        if seconds < 0.5 && !viewed {
            return Ok(());
        }
        let viewed = i64::from(viewed);
        let key = path.key_bytes();
        let now = now_secs();
        let transaction = self.connection.unchecked_transaction()?;
        transaction.execute(
            "INSERT INTO watch (hash, path, views, watched_seconds, first_viewed, last_viewed)
             VALUES (?1, ?2, ?3, ?4, ?5, ?5)
             ON CONFLICT (hash) DO UPDATE SET
                 path = excluded.path,
                 views = watch.views + excluded.views,
                 watched_seconds = watch.watched_seconds + excluded.watched_seconds,
                 last_viewed = excluded.last_viewed",
            params![hash, key, viewed, seconds, now],
        )?;
        if viewed == 1 {
            transaction.execute("INSERT INTO play (hash, at) VALUES (?1, ?2)", params![hash, now])?;
        }
        transaction.commit()
    }

    /// Adds to the time the file with content hash `hash` was watched at each part of its length, the parts being
    /// `part_seconds` long: `seconds[i]` is added to part `i`. Times that are not above zero are ignored. Time kept for
    /// parts of another length is dropped, as it cannot be added to these.
    pub fn record_heat(&mut self, hash: &str, part_seconds: f64, seconds: &[f64]) -> rusqlite::Result<()> {
        let transaction = self.connection.transaction()?;
        let kept: Option<f64> = transaction
            .query_row("SELECT seconds FROM heat_length WHERE hash = ?1", params![hash], |row| row.get(0))
            .optional()?;
        if kept.is_none_or(|kept| (kept - part_seconds).abs() > 1e-6) {
            transaction.execute("DELETE FROM heat WHERE hash = ?1", params![hash])?;
            transaction.execute("INSERT OR REPLACE INTO heat_length (hash, seconds) VALUES (?1, ?2)", params![hash, part_seconds])?;
        }
        {
            let mut statement = transaction.prepare(
                "INSERT INTO heat (hash, bucket, seconds) VALUES (?1, ?2, ?3)
                 ON CONFLICT (hash, bucket) DO UPDATE SET seconds = heat.seconds + excluded.seconds",
            )?;
            for (bucket, &seconds) in seconds.iter().enumerate() {
                if seconds > 0.0 {
                    statement.execute(params![hash, bucket as i64, seconds])?;
                }
            }
        }
        transaction.commit()
    }

    /// How long each part is of the file with content hash `hash` that its time watched is kept for, and the time it was
    /// watched at each part, in seconds, first part first. The time is empty for a file with none recorded.
    pub fn heat(&self, hash: &str) -> rusqlite::Result<(f64, Vec<f64>)> {
        let length: Option<f64> =
            self.connection.query_row("SELECT seconds FROM heat_length WHERE hash = ?1", params![hash], |row| row.get(0)).optional()?;
        let Some(length) = length else { return Ok((0.0, Vec::new())) };
        let mut statement = self.connection.prepare("SELECT bucket, seconds FROM heat WHERE hash = ?1")?;
        let rows = statement.query_map(params![hash], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, f64>(1)?)))?;
        let mut heat = Vec::new();
        for row in rows {
            let (bucket, seconds) = row?;
            // A bucket past the cap would size the result; such a row is corrupt, so it is dropped rather
            // than letting it allocate (see `MAX_HEAT_BUCKETS`).
            if let Ok(slot) = usize::try_from(bucket) {
                if slot >= MAX_HEAT_BUCKETS {
                    continue;
                }
                if slot >= heat.len() {
                    heat.resize(slot + 1, 0.0);
                }
                heat[slot] = seconds;
            }
        }
        Ok((length, heat))
    }

    /// The rating, from 1 to 100, of the file with content hash `hash`, if it has one.
    pub fn rating(&self, hash: &str) -> rusqlite::Result<Option<u8>> {
        self.connection
            .query_row("SELECT value FROM rating WHERE hash = ?1", params![hash], |row| row.get::<_, i64>(0))
            .optional()
            .map(|value| value.map(|value| value.clamp(1, 100) as u8))
    }

    /// Rates the file with content hash `hash`, from 1 to 100, or takes its rating away with `None`.
    pub fn set_rating(&self, hash: &str, rating: Option<u8>) -> rusqlite::Result<()> {
        match rating {
            Some(value) => self.connection.execute(
                "INSERT INTO rating (hash, value) VALUES (?1, ?2) ON CONFLICT (hash) DO UPDATE SET value = excluded.value",
                params![hash, i64::from(value.clamp(1, 100))],
            )?,
            None => self.connection.execute("DELETE FROM rating WHERE hash = ?1", params![hash])?,
        };
        Ok(())
    }

    /// When each view of the file with content hash `hash` counted, in Unix seconds, oldest first.
    pub fn plays(&self, hash: &str) -> rusqlite::Result<Vec<i64>> {
        let mut statement = self.connection.prepare("SELECT at FROM play WHERE hash = ?1 ORDER BY at")?;
        let plays = statement.query_map(params![hash], |row| row.get(0))?.collect();
        plays
    }

    /// Replaces the history of the file with content hash `hash`, last seen at `path`: its views, the time watched and
    /// when each view was. A file with no views and no time has no history left. The first and last views are taken
    /// from `plays` when it has any.
    pub fn replace_watch(
        &mut self,
        hash: &str,
        path: &Location,
        views: u64,
        watched_seconds: f64,
        plays: &[i64],
    ) -> rusqlite::Result<()> {
        let transaction = self.connection.transaction()?;
        transaction.execute("DELETE FROM play WHERE hash = ?1", params![hash])?;
        for at in plays {
            transaction.execute("INSERT INTO play (hash, at) VALUES (?1, ?2)", params![hash, at])?;
        }
        if views == 0 && watched_seconds < 0.5 {
            transaction.execute("DELETE FROM watch WHERE hash = ?1", params![hash])?;
            transaction.execute("DELETE FROM heat WHERE hash = ?1", params![hash])?;
            transaction.execute("DELETE FROM heat_length WHERE hash = ?1", params![hash])?;
        } else {
            let now = now_secs();
            let first = plays.iter().min().copied().unwrap_or(now);
            let last = plays.iter().max().copied().unwrap_or(now);
            transaction.execute(
                "INSERT INTO watch (hash, path, views, watched_seconds, first_viewed, last_viewed)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT (hash) DO UPDATE SET
                     path = excluded.path, views = excluded.views, watched_seconds = excluded.watched_seconds,
                     first_viewed = excluded.first_viewed, last_viewed = excluded.last_viewed",
                params![hash, path.key_bytes(), i64_from_u64(views), watched_seconds.max(0.0), first, last],
            )?;
        }
        transaction.commit()
    }

    /// The history of the file with content hash `hash`, if it has been watched.
    pub fn watch_entry(&self, hash: &str) -> rusqlite::Result<Option<WatchEntry>> {
        self.connection
            .query_row(
                "SELECT hash, path, views, watched_seconds, first_viewed, last_viewed FROM watch WHERE hash = ?1",
                params![hash],
                watch_entry_row,
            )
            .optional()
    }

    /// The views and watched time of the file last seen at `path`, added up over every record that names it. This is
    /// for looking a file up in the browse view, where reading the file to find its content hash would be too slow.
    pub fn watch_totals_at(&self, path: &Location) -> rusqlite::Result<Option<(u64, f64)>> {
        let key = path.key_bytes();
        let (views, seconds): (i64, f64) = self.connection.query_row(
            "SELECT COALESCE(SUM(views), 0), COALESCE(SUM(watched_seconds), 0) FROM watch WHERE path = ?1",
            params![key],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let views = u64_from_i64(views);
        if views > 0 || seconds >= 0.5 { Ok(Some((views, seconds))) } else { Ok(None) }
    }

    /// The rating, from 1 to 100, of the file last seen at `path`. Like `watch_totals_at`, this is for the browse view,
    /// which cannot read each file to find its content hash; a file that has been rated but never watched is not found.
    pub fn rating_at(&self, path: &Location) -> rusqlite::Result<Option<u8>> {
        self.connection
            .query_row(
                "SELECT MAX(rating.value) FROM watch JOIN rating ON rating.hash = watch.hash WHERE watch.path = ?1",
                params![path.key_bytes()],
                |row| row.get::<_, Option<i64>>(0),
            )
            .map(|value| value.map(|value| value.clamp(1, 100) as u8))
    }

    /// The history of every watched file, at the path each was last seen at, newest first.
    pub fn all_watch(&self) -> rusqlite::Result<Vec<WatchEntry>> {
        let mut statement = self.connection.prepare(
            "SELECT hash, path, views, watched_seconds, first_viewed, last_viewed
             FROM watch ORDER BY last_viewed DESC, hash",
        )?;
        let entries = statement.query_map([], watch_entry_row)?.collect();
        entries
    }

    /// The most recently watched files, newest first, at most `limit`.
    pub fn recent_watch(&self, limit: usize) -> rusqlite::Result<Vec<WatchEntry>> {
        let mut statement = self.connection.prepare(
            "SELECT hash, path, views, watched_seconds, first_viewed, last_viewed
             FROM watch ORDER BY last_viewed DESC, hash LIMIT ?1",
        )?;
        let entries = statement.query_map(params![i64::try_from(limit).unwrap_or(i64::MAX)], watch_entry_row)?.collect();
        entries
    }

    /// Removes the whole viewing history.
    pub fn clear_watch(&self) -> rusqlite::Result<()> {
        let transaction = self.connection.unchecked_transaction()?;
        transaction.execute("DELETE FROM watch", [])?;
        transaction.execute("DELETE FROM play", [])?;
        transaction.execute("DELETE FROM heat", [])?;
        transaction.execute("DELETE FROM heat_length", [])?;
        transaction.commit()
    }

    /// Removes the viewing history of the files with content hashes `hashes`, including the time watched at each part of a
    /// video. Their ratings are kept.
    pub fn forget_watch(&mut self, hashes: &[String]) -> rusqlite::Result<()> {
        let transaction = self.connection.transaction()?;
        for table in ["watch", "play", "heat", "heat_length"] {
            let mut statement = transaction.prepare(&format!("DELETE FROM {table} WHERE hash = ?1"))?;
            for hash in hashes {
                statement.execute(params![hash])?;
            }
        }
        transaction.commit()
    }

    /// What another system was last fetched as saying of the file at `path`, if it was fetched.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn remote_info(&self, path: &Location) -> rusqlite::Result<Option<StoredRemote>> {
        self.connection
            .query_row(
                "SELECT found, title, tags, performers, rating, fetched_at FROM remote_info WHERE path = ?1",
                params![path.key_bytes()],
                |row| stored_remote(row, 0),
            )
            .optional()
    }

    /// What another system was last fetched as saying of each of `paths`, in one pass.
    pub fn remote_infos(&self, paths: &[Location]) -> rusqlite::Result<Vec<(Location, StoredRemote)>> {
        let mut statement = self
            .connection
            .prepare("SELECT path, found, title, tags, performers, rating, fetched_at FROM remote_info WHERE path = ?1")?;
        let mut found = Vec::new();
        for path in paths {
            let known = statement.query_row(params![path.key_bytes()], |row| {
                let location: Location = Location::from_key_bytes(&row.get::<_, Vec<u8>>(0)?);
                Ok((location, stored_remote(row, 1)?))
            });
            match known {
                Ok(stored) => found.push(stored),
                Err(rusqlite::Error::QueryReturnedNoRows) => {}
                Err(err) => return Err(err),
            }
        }
        Ok(found)
    }

    /// Keeps what another system now says of the file at `path`, fetched now.
    pub fn set_remote_info(
        &self,
        path: &Location,
        found: bool,
        title: Option<&str>,
        tags: &[String],
        performers: &[String],
        rating: Option<u8>,
    ) -> rusqlite::Result<()> {
        let fetched_at = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |when| i64_from_u64(when.as_secs()));
        self.connection.execute(
            "INSERT INTO remote_info (path, found, title, tags, performers, rating, fetched_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT (path) DO UPDATE SET found = excluded.found, title = excluded.title, tags = excluded.tags,
                 performers = excluded.performers, rating = excluded.rating, fetched_at = excluded.fetched_at",
            params![
                path.key_bytes(),
                found as i64,
                title,
                serde_json::to_string(tags).unwrap_or_else(|_| "[]".to_owned()),
                serde_json::to_string(performers).unwrap_or_else(|_| "[]".to_owned()),
                rating.map(i64::from),
                fetched_at
            ],
        )?;
        Ok(())
    }

    /// Gives the file at `path` this remote title where one was kept for it, fetched now, keeping the rest
    /// as it was: a title changed through the editor, whose other facts are not known here.
    pub fn set_remote_title(&self, path: &Location, title: Option<&str>) -> rusqlite::Result<()> {
        let fetched_at = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |when| i64_from_u64(when.as_secs()));
        self.connection.execute(
            "UPDATE remote_info SET title = ?2, fetched_at = ?3 WHERE path = ?1",
            params![path.key_bytes(), title, fetched_at],
        )?;
        Ok(())
    }

    /// The frame set as the video's thumbnail, if one is set.
    pub fn thumbnail_frame(&self, path: &Location) -> rusqlite::Result<Option<i64>> {
        self.connection
            .query_row("SELECT frame FROM thumbnail_frame WHERE path = ?1", params![path.key_bytes()], |row| row.get(0))
            .optional()
    }

    /// Sets the frame to make the video's thumbnail from, or takes the choice back for `None`.
    pub fn set_thumbnail_frame(&self, path: &Location, frame: Option<i64>) -> rusqlite::Result<()> {
        let key = path.key_bytes();
        match frame {
            Some(frame) => {
                self.connection.execute(
                    "INSERT INTO thumbnail_frame (path, frame) VALUES (?1, ?2)
                     ON CONFLICT (path) DO UPDATE SET frame = excluded.frame",
                    params![key, frame],
                )?;
            }
            None => {
                self.connection.execute("DELETE FROM thumbnail_frame WHERE path = ?1", params![key])?;
            }
        }
        Ok(())
    }

    /// The crop locked for the video at `path`, if one is.
    pub fn video_crop(&self, path: &Location) -> rusqlite::Result<Option<CropRect>> {
        self.connection
            .query_row(
                "SELECT width, height, left, top FROM video_crop WHERE path = ?1",
                params![path.key_bytes()],
                |row| {
                    let (width, height, left, top) = (row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?);
                    Ok(CropRect { width, height, left, top })
                },
            )
            .optional()
    }

    /// Keeps the crop locked for the video at `path`, or clears it for `None`.
    pub fn set_video_crop(&self, path: &Location, crop: Option<CropRect>) -> rusqlite::Result<()> {
        let key = path.key_bytes();
        match crop {
            Some(crop) => {
                self.connection.execute(
                    "INSERT INTO video_crop (path, width, height, left, top) VALUES (?1, ?2, ?3, ?4, ?5)
                     ON CONFLICT (path) DO UPDATE SET width = excluded.width, height = excluded.height,
                         left = excluded.left, top = excluded.top",
                    params![key, crop.width, crop.height, crop.left, crop.top],
                )?;
            }
            None => {
                self.connection.execute("DELETE FROM video_crop WHERE path = ?1", params![key])?;
            }
        }
        Ok(())
    }

    /// Whether the file at `path` is a favourite.
    pub fn is_favourite(&self, path: &Location) -> rusqlite::Result<bool> {
        self.connection.query_row("SELECT EXISTS (SELECT 1 FROM favourite WHERE path = ?1)", params![path.key_bytes()], |row| row.get(0))
    }

    /// Every favourite, in the order they were made.
    pub fn favourites(&self) -> rusqlite::Result<Vec<Location>> {
        let mut statement = self.connection.prepare("SELECT path FROM favourite ORDER BY rowid")?;
        let rows = statement.query_map([], |row| row.get::<_, Vec<u8>>(0))?;
        rows.map(|row| row.map(|bytes| Location::from_key_bytes(&bytes))).collect()
    }

    /// Makes the file at `path` a favourite, or takes it back.
    pub fn set_favourite(&self, path: &Location, favourite: bool) -> rusqlite::Result<()> {
        let key = path.key_bytes();
        if favourite {
            self.connection.execute("INSERT OR IGNORE INTO favourite (path) VALUES (?1)", params![key])?;
        } else {
            self.connection.execute("DELETE FROM favourite WHERE path = ?1", params![key])?;
        }
        Ok(())
    }

    /// Makes each of `items` a favourite, or takes it back, in one transaction: either every change is kept
    /// or none is, so a batch write (such as `favourites.set` over IPC) cannot stop halfway through its list.
    pub fn set_favourites(&self, items: &[(Location, bool)]) -> rusqlite::Result<()> {
        let transaction = self.connection.unchecked_transaction()?;
        for (path, favourite) in items {
            let key = path.key_bytes();
            if *favourite {
                transaction.execute("INSERT OR IGNORE INTO favourite (path) VALUES (?1)", params![key])?;
            } else {
                transaction.execute("DELETE FROM favourite WHERE path = ?1", params![key])?;
            }
        }
        transaction.commit()
    }
}

/// A database integer as a `u64`, saturating: a negative value kept by a corrupt row counts as none, rather
/// than wrapping to an enormous count.
fn u64_from_i64(value: i64) -> u64 {
    u64::try_from(value).unwrap_or(0)
}

/// A `u64` the database holds as an `i64`, saturating at the largest `i64` instead of wrapping negative.
fn i64_from_u64(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

/// A database integer as a `u32`, saturating: below zero counts as none, past `u32::MAX` as the maximum.
fn u32_from_i64(value: i64) -> u32 {
    match u32::try_from(value) {
        Ok(value) => value,
        Err(_) if value < 0 => 0,
        Err(_) => u32::MAX,
    }
}

/// One row of `watch`, as a `WatchEntry`.
fn watch_entry_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<WatchEntry> {
    let path: Vec<u8> = row.get(1)?;
    Ok(WatchEntry {
        hash: row.get(0)?,
        path: Location::from_key_bytes(&path),
        views: u64_from_i64(row.get(2)?),
        watched_seconds: row.get(3)?,
        first_viewed: row.get(4)?,
        last_viewed: row.get(5)?,
    })
}

/// The current time in Unix seconds.
pub fn now_secs() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |time| i64_from_u64(time.as_secs()))
}

impl MetadataStore for MediaIndex {
    fn lookup(&self, path: &Location, mtime: i64, size: u64) -> Option<Stored> {
        let row = self
            .connection
            .query_row(
                "SELECT mtime, size, hash, file_type, width, height, duration, frame_rate, codec, audio_codec, bit_rate
                 FROM file WHERE path = ?1",
                params![path.key_bytes()],
                |row| {
                    let stored = Stored {
                        metadata: MediaMetadata {
                            width: row.get::<_, Option<i64>>(4)?.map(u32_from_i64),
                            height: row.get::<_, Option<i64>>(5)?.map(u32_from_i64),
                            duration: row.get(6)?,
                            frame_rate: row.get(7)?,
                            codec: row.get(8)?,
                            audio_codec: row.get(9)?,
                            bit_rate: row.get::<_, Option<i64>>(10)?.map(u64_from_i64),
                        },
                        hash: row.get(2)?,
                        file_type: row.get(3)?,
                        probe: None,
                    };
                    Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?, stored))
                },
            )
            .optional();
        match row {
            Ok(Some((row_mtime, row_size, stored))) if row_mtime == mtime && u64_from_i64(row_size) == size => Some(stored),
            Ok(Some(_)) => {
                self.forget_or_log(path);
                None
            }
            Ok(None) => None,
            Err(err) => {
                eprintln!("rsimgv: could not read the search index: {err}");
                None
            }
        }
    }

    fn record(&self, path: &Location, mtime: i64, size: u64, stored: &Stored) -> io::Result<()> {
        let key = path.key_bytes();
        let metadata = &stored.metadata;
        let name = file_name(path);
        let transaction = self.connection.unchecked_transaction().map_err(io::Error::other)?;
        // Replacing the file's row removes its probe nodes with it.
        if transaction.execute("DELETE FROM file WHERE path = ?1", params![key]).map_err(io::Error::other)? > 0 {
            crate::debug_log!("index-update: {name} removed");
        }
        transaction
            .execute(
                "INSERT INTO file (path, mtime, size, hash, file_type, width, height, duration, frame_rate, codec,
                                   audio_codec, bit_rate)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                params![
                    key,
                    mtime,
                    i64_from_u64(size),
                    stored.hash,
                    stored.file_type,
                    metadata.width.map(i64::from),
                    metadata.height.map(i64::from),
                    metadata.duration,
                    metadata.frame_rate,
                    metadata.codec,
                    metadata.audio_codec,
                    metadata.bit_rate.map(i64_from_u64),
                ],
            )
            .map_err(io::Error::other)?;
        if let Some(probe) = &stored.probe {
            let file_id = transaction.last_insert_rowid();
            let slot = Slot { parent: None, parent_label: "", key: None, position: None };
            insert_node(&transaction, &name, file_id, slot, probe).map_err(io::Error::other)?;
        }
        transaction.commit().map_err(io::Error::other)
    }

    fn forget(&self, path: &Location) -> io::Result<()> {
        let removed = self
            .connection
            .execute("DELETE FROM file WHERE path = ?1", params![path.key_bytes()])
            .map_err(io::Error::other)?;
        if removed > 0 {
            crate::debug_log!("index-update: {} removed", file_name(path));
        }
        // Deleting the file took its probe nodes with it; the words only they used go too.
        delete_orphan_probe_words(&self.connection).map_err(io::Error::other)?;
        Ok(())
    }

    fn keeps_hash(&self) -> bool {
        true
    }

    /// Matches each file's row, then keeps only the files that are still as the row says: a file that has gone, or
    /// changed since, is forgotten rather than found.
    // Nothing searches yet; the search bar will.
    #[allow(dead_code)]
    fn search(&self, tokens: &[Token]) -> Option<Vec<Location>> {
        let rows = self
            .connection
            .prepare("SELECT path, mtime, size, file_type, width, height, duration, frame_rate FROM file")
            .and_then(|mut statement| {
                statement
                    .query_map([], |row| {
                        let path: Vec<u8> = row.get(0)?;
                        let facts = Facts {
                            name: String::new(),
                            content_type: row.get::<_, Option<String>>(3)?.unwrap_or_default(),
                            size: u64_from_i64(row.get(2)?),
                            modified: row.get(1)?,
                            width: row.get::<_, Option<i64>>(4)?.map(u32_from_i64),
                            height: row.get::<_, Option<i64>>(5)?.map(u32_from_i64),
                            duration: row.get(6)?,
                            fps: row.get(7)?,
                        };
                        Ok((Location::from_key_bytes(&path), facts))
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()
            });
        let rows = match rows {
            Ok(rows) => rows,
            Err(err) => {
                eprintln!("rsimgv: could not search the search index: {err}");
                return Some(Vec::new());
            }
        };
        let mut found = Vec::new();
        for (path, facts) in rows {
            let facts = Facts { name: file_name(&path), ..facts };
            if !matches_all(tokens, &facts) {
                continue;
            }
            match current_stat(&path) {
                Some((mtime, size)) if self.lookup(&path, mtime, size).is_some() => found.push(path),
                Some(_) => {}
                None => self.forget_or_log(&path),
            }
        }
        Some(found)
    }
}

impl MediaIndex {
    /// Forgets `path`, logging a failure, since a lookup has no way to report one.
    fn forget_or_log(&self, path: &Location) {
        if let Err(err) = self.forget(path) {
            eprintln!("rsimgv: could not remove an out-of-date search index row: {err}");
        }
    }
}

/// The name of the file at `path`, as its last component, lossily.
fn file_name(path: &Location) -> String {
    path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default()
}

/// The modification time in Unix seconds and the size in bytes of the file at `path`, if they can be read.
#[allow(dead_code)] // Used by the search, which nothing calls yet.
fn current_stat(path: &Location) -> Option<(i64, u64)> {
    let metadata = blocking::stat(path).ok()?;
    Some((metadata.modified?, metadata.size))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn index() -> (MediaIndex, PathBuf) {
        let dir = std::env::temp_dir().join(format!("rsimgv-index-test-{}-{:?}", std::process::id(), std::thread::current().id()));
        let _ = std::fs::remove_dir_all(&dir);
        (MediaIndex::open(&dir.join("index.sqlite3")).unwrap(), dir.join("clip.mp4"))
    }

    #[test]
    fn a_stale_record_is_removed_when_looked_up() {
        let (index, path) = index();
        let stored = Stored {
            metadata: MediaMetadata { width: Some(1920), height: Some(1080), duration: Some(12.5), ..MediaMetadata::default() },
            hash: Some("0123456789abcdef".into()),
            file_type: Some("video/mp4".into()),
            probe: None,
        };
        index.record(&crate::vfs::Location::local(&path), 100, 4096, &stored).unwrap();
        assert_eq!(index.lookup(&crate::vfs::Location::local(&path), 100, 4096), Some(stored), "the record is current");
        assert_eq!(index.lookup(&crate::vfs::Location::local(&path), 101, 4096), None, "a changed modification time is out of date");
        assert_eq!(index.lookup(&crate::vfs::Location::local(&path), 100, 4096), None, "the out-of-date record was removed, so it is gone for good");
    }

    #[test]
    fn a_changed_size_is_out_of_date() {
        let (index, path) = index();
        let stored = Stored {
            metadata: MediaMetadata { width: Some(1920), height: Some(1080), ..MediaMetadata::default() },
            ..Stored::default()
        };
        index.record(&crate::vfs::Location::local(&path), 100, 4096, &stored).unwrap();
        assert_eq!(index.lookup(&crate::vfs::Location::local(&path), 100, 8192), None, "the size changed but the modification time did not");
        assert_eq!(index.lookup(&crate::vfs::Location::local(&path), 100, 8192), None, "the out-of-date record was removed");
    }

    #[test]
    fn a_probe_is_kept_as_a_tree_and_rebuilt_as_it_was() {
        let (index, path) = index();
        let probe = json!({
            "streams": [
                {"index": 0, "codec_type": "video", "width": 1920, "tags": {"encoder": "Lavf"}},
                {"index": 1, "codec_type": "audio", "disposition": {"default": 1, "forced": false}},
            ],
            "format": {"format_name": "mov", "duration": "12.5", "tags": {"title": "Holiday"}},
        });
        let stored = Stored { probe: Some(probe.clone()), ..Stored::default() };
        index.record(&crate::vfs::Location::local(&path), 100, 4096, &stored).unwrap();
        assert_eq!(index.probe_of(&crate::vfs::Location::local(&path)).unwrap(), Some(probe));
    }

    #[test]
    fn the_watch_history_survives_a_metadata_rebuild() {
        let dir = std::env::temp_dir().join(format!("rsimgv-index-watch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let file = dir.join("index.sqlite3");
        let path = dir.join("clip.mp4");
        let index = MediaIndex::open(&file).unwrap();
        index.record_watch("abc", &crate::vfs::Location::local(&path), true, 12.0).unwrap();
        drop(index);
        // An older layout makes the metadata be dropped and read again; the history is not metadata.
        rusqlite::Connection::open(&file).unwrap().pragma_update(None, "user_version", 0).unwrap();
        let index = MediaIndex::open(&file).unwrap();
        assert_eq!(index.watch_entry("abc").unwrap().unwrap().views, 1);
        assert_eq!(index.watch_entry("abc").unwrap().unwrap().watched_seconds, 12.0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn any_key_at_any_depth_is_searchable_by_its_value() {
        let (index, path) = index();
        let probe = json!({
            "format": {"tags": {"title": "Holiday"}, "duration": "12.5"},
            "streams": [{"codec_type": "video", "tags": {"encoder": "Lavf"}, "disposition": {"default": 1}}],
        });
        let stored = Stored { probe: Some(probe), ..Stored::default() };
        index.record(&crate::vfs::Location::local(&path), 100, 4096, &stored).unwrap();
        assert_eq!(index.files_with_key("title", "holiday").unwrap(), vec![path.clone()], "any case matches");
        assert_eq!(index.files_with_key("encoder", "Lavf").unwrap(), vec![path.clone()], "a stream's tag is found");
        assert_eq!(index.files_with_key("default", "1").unwrap(), vec![path.clone()], "a disposition is found");
        assert!(index.files_with_key("title", "Summer").unwrap().is_empty());
        index.forget(&crate::vfs::Location::local(&path)).unwrap();
        assert!(index.files_with_key("title", "Holiday").unwrap().is_empty(), "forgetting removes the probe too");
    }

    #[test]
    fn a_heat_bucket_past_the_cap_does_not_resize_the_result() {
        let (mut index, path) = index();
        let _ = path;
        index.record_heat("abc", 5.0, &[1.0, 0.0, 3.0]).unwrap();
        // A corrupt bucket far past anything the write path makes: reading it back must not allocate for it.
        index
            .connection
            .execute(
                "INSERT INTO heat (hash, bucket, seconds) VALUES (?1, ?2, ?3)",
                rusqlite::params!["abc", MAX_HEAT_BUCKETS as i64 + 5, 9.0],
            )
            .unwrap();
        assert_eq!(index.heat("abc").unwrap(), (5.0, vec![1.0, 0.0, 3.0]), "the over-cap bucket is dropped, the rest kept");
    }

    #[test]
    fn orphan_probe_words_are_collected_on_forget_and_on_open() {
        let dir = std::env::temp_dir().join(format!("rsimgv-index-words-{}-{:?}", std::process::id(), std::thread::current().id()));
        let _ = std::fs::remove_dir_all(&dir);
        let file = dir.join("index.sqlite3");
        let path = dir.join("clip.mp4");
        let location = crate::vfs::Location::local(&path);
        let words = |index: &MediaIndex| {
            index.connection.query_row("SELECT COUNT(*) FROM probe_word", [], |row| row.get::<_, i64>(0)).unwrap()
        };
        let index = MediaIndex::open(&file).unwrap();
        let stored = Stored { probe: Some(json!({"format": {"title": "Holiday"}})), ..Stored::default() };
        index.record(&location, 100, 4096, &stored).unwrap();
        assert!(words(&index) > 0, "the probe's words are kept while its file is");
        index.forget(&location).unwrap();
        assert_eq!(words(&index), 0, "forgetting the file collects the words only it used");
        index.connection.execute("INSERT INTO probe_word (text) VALUES ('orphan')", []).unwrap();
        drop(index);
        let reopened = MediaIndex::open(&file).unwrap();
        assert_eq!(words(&reopened), 0, "an orphan left behind is collected when the index opens");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An empty shared cache, as [`shared`] starts with.
    fn shared_cache() -> SharedCache {
        SharedCache { handle: None, newer_than_build: None, last_attempt: None }
    }

    #[test]
    fn a_database_newer_than_this_build_is_rejected_and_left_alone() {
        let dir = std::env::temp_dir().join(format!("rsimgv-index-newer-{}-{:?}", std::process::id(), std::thread::current().id()));
        let _ = std::fs::remove_dir_all(&dir);
        let file = dir.join("index.sqlite3");
        std::fs::create_dir_all(&dir).unwrap();
        rusqlite::Connection::open(&file).unwrap().pragma_update(None, "user_version", VERSION + 1).unwrap();
        match MediaIndex::open(&file) {
            Ok(_) => panic!("a database from a newer build must not be opened, let alone rebuilt"),
            Err(err) => assert!(format!("{err:#}").contains("newer than this build"), "{err:#}"),
        }
        let version: i64 = rusqlite::Connection::open(&file).unwrap().query_row("PRAGMA user_version", [], |row| row.get(0)).unwrap();
        assert_eq!(version, VERSION + 1, "the refusal leaves the database as it was");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_shared_index_opens_once_and_every_clone_is_the_same_connection() {
        let dir = std::env::temp_dir().join(format!("rsimgv-index-shared-{}-{:?}", std::process::id(), std::thread::current().id()));
        let _ = std::fs::remove_dir_all(&dir);
        let file = dir.join("index.sqlite3");
        let path = dir.join("clip.mp4");
        let mut cache = shared_cache();
        let now = Instant::now();
        let first = shared_with(&mut cache, &file, now).expect("the shared index opens");
        let second = shared_with(&mut cache, &file, now).expect("the shared index is still there");
        assert!(Arc::ptr_eq(&first, &second), "asking again gives the one connection, not a new open");
        first.lock().unwrap().record_watch("abc", &crate::vfs::Location::local(&path), true, 3.0).unwrap();
        assert_eq!(second.lock().unwrap().watch_entry("abc").unwrap().unwrap().views, 1, "a write through one clone is read through the other");
        drop((first, second));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_failed_shared_open_is_throttled_but_retried_not_cached_forever() {
        let dir = std::env::temp_dir().join(format!("rsimgv-index-retry-{}-{:?}", std::process::id(), std::thread::current().id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // A regular file where the bad database's directory would be: opening through it always fails.
        let blocker = dir.join("blocker");
        std::fs::write(&blocker, b"not a directory").unwrap();
        let bad = blocker.join("index.sqlite3");
        let good = dir.join("index.sqlite3");
        let mut cache = shared_cache();
        let now = Instant::now();
        assert!(shared_with(&mut cache, &bad, now).is_none(), "the bad path fails to open");
        assert!(shared_with(&mut cache, &good, now).is_none(), "an immediate retry is throttled, not another open");
        let retry = shared_with(&mut cache, &good, now + Duration::from_secs(6)).expect("after the backoff the good path opens");
        drop(retry);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_newer_database_is_the_one_shared_failure_that_stays_cached() {
        let dir = std::env::temp_dir().join(format!("rsimgv-index-newer-shared-{}-{:?}", std::process::id(), std::thread::current().id()));
        let _ = std::fs::remove_dir_all(&dir);
        let file = dir.join("index.sqlite3");
        std::fs::create_dir_all(&dir).unwrap();
        rusqlite::Connection::open(&file).unwrap().pragma_update(None, "user_version", VERSION + 1).unwrap();
        let mut cache = shared_cache();
        let now = Instant::now();
        assert!(shared_with(&mut cache, &file, now).is_none());
        assert!(cache.newer_than_build.is_some(), "the refusal is remembered");
        // Even after the backoff, and even once the version is lowered by hand, the cached refusal stands:
        // this build has already decided the database is not its to open.
        rusqlite::Connection::open(&file).unwrap().pragma_update(None, "user_version", VERSION).unwrap();
        assert!(shared_with(&mut cache, &file, now + Duration::from_secs(3600)).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_batch_of_favourites_is_applied_together() {
        let (index, path) = index();
        let other = crate::vfs::Location::local(path.parent().unwrap().join("other.mp4"));
        let clip = crate::vfs::Location::local(&path);
        index.set_favourites(&[(clip.clone(), true), (other.clone(), true)]).unwrap();
        assert!(index.is_favourite(&clip).unwrap() && index.is_favourite(&other).unwrap());
        index.set_favourites(&[(clip, false), (other.clone(), false)]).unwrap();
        assert!(index.favourites().unwrap().is_empty(), "the batch takes them both back");
    }
}
