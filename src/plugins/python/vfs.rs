//! Filesystems written in Python: the adapter that serves a scheme with a plugin's object, and the `rsimgv.vfs`
//! module a plugin reads other locations through.
//!
//! The app calls a filesystem's methods from several threads, but one at a time: each filesystem has a lock, taken
//! with the interpreter released, which a thread that already holds it passes straight through, so a filesystem may
//! open a file of its own scheme (an archive inside an archive) from within a call.

use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::ThreadId;

use pyo3::exceptions::{
    PyFileNotFoundError, PyNotImplementedError, PyOSError, PyPermissionError, PyValueError,
};
use pyo3::prelude::*;
use pyo3::types::{PyAny, PyBytes, PyDict, PyModule};

#[cfg(test)]
use super::api;
use crate::vfs::{
    self, Cancel, Capabilities, Change, ChangeSink, EditableProperty, Enrichment, FileKind, Location, Metadata, PropertyGroup,
    PropertyKind, Provider, ReadSeek, VfsError, WatchGuard,
};

/// Files given to the app per batch of a listing.
const BATCH_SIZE: usize = 100;

/// A lock that the thread holding it can take again.
#[derive(Default)]
struct Reentrant {
    holder: Mutex<Option<(ThreadId, usize)>>,
    released: Condvar,
}

struct Held<'a>(&'a Reentrant);

impl Reentrant {
    fn lock(&self) -> Held<'_> {
        // The abandon flag is never set, so the lock cannot be abandoned.
        self.lock_while(&AtomicBool::new(false)).expect("an unconditional lock is never abandoned")
    }

    /// As `lock`, but a thread that is not the holder abandons (returns `None`) once `abandon` is set, so the
    /// threads of a retired filesystem stop waiting behind a call that will never finish.
    fn lock_while(&self, abandon: &AtomicBool) -> Option<Held<'_>> {
        let me = std::thread::current().id();
        let mut holder = self.holder.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        loop {
            match &mut *holder {
                None => {
                    if abandon.load(Ordering::SeqCst) {
                        return None;
                    }
                    *holder = Some((me, 1));
                    return Some(Held(self));
                }
                Some((thread, depth)) if *thread == me => {
                    *depth += 1;
                    return Some(Held(self));
                }
                Some(_) => {
                    let (guard, timeout) = self
                        .released
                        .wait_timeout(holder, std::time::Duration::from_millis(10))
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    holder = guard;
                    if timeout.timed_out() && abandon.load(Ordering::SeqCst) {
                        return None;
                    }
                }
            }
        }
    }

    /// Wakes every thread waiting on this lock, so they can notice abandonment.
    fn wake_all(&self) {
        self.released.notify_all();
    }
}

impl Drop for Held<'_> {
    fn drop(&mut self) {
        let mut holder = self.0.holder.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some((_, depth)) = &mut *holder {
            *depth -= 1;
            if *depth == 0 {
                *holder = None;
                self.0.released.notify_one();
            }
        }
    }
}

/// What a filesystem and the files it has open share.
struct Shared {
    plugin: String,
    generation: u64,
    lock: Reentrant,
    /// Set when the plugin is stopped, after which nothing more of it is called.
    retired: AtomicBool,
}

impl Shared {
    fn stopped<T>(&self) -> Result<T, VfsError> {
        Err(VfsError::Unavailable(format!("The plugin {} has been stopped", self.plugin)))
    }

    /// Runs `call` on `object` as this filesystem's plugin. The filesystem lock is held only briefly — to
    /// check retirement and clone the provider object — and dropped before the Python call, so a hung plugin
    /// method holds no lock its other threads wait for (the GIL still serialises Python execution itself).
    /// A retired filesystem abandons before the lock is even attempted, and while waiting for it.
    fn call<T>(&self, object: &Py<PyAny>, call: impl FnOnce(&Bound<'_, PyAny>) -> PyResult<T>) -> Result<T, VfsError> {
        self.call_inner(object, false, call)
    }

    /// As `call`, but attempts the Python call even when retired: cleanup (unwatch, file close) must be
    /// issued for a stopped plugin, whose threads would otherwise abandon it unattempted.
    fn call_forced<T>(&self, object: &Py<PyAny>, call: impl FnOnce(&Bound<'_, PyAny>) -> PyResult<T>) -> Result<T, VfsError> {
        self.call_inner(object, true, call)
    }

    fn call_inner<T>(
        &self,
        object: &Py<PyAny>,
        forced: bool,
        call: impl FnOnce(&Bound<'_, PyAny>) -> PyResult<T>,
    ) -> Result<T, VfsError> {
        if !forced && self.retired.load(Ordering::SeqCst) {
            return self.stopped();
        }
        Python::attach(|py| {
            let object = {
                // Waiting for the lock with the interpreter held would stop the thread that holds it.
                let held = if forced {
                    Some(py.detach(|| self.lock.lock()))
                } else {
                    py.detach(|| self.lock.lock_while(&self.retired))
                };
                let Some(_held) = held else { return self.stopped() };
                if !forced && self.retired.load(Ordering::SeqCst) {
                    return self.stopped();
                }
                object.clone_ref(py)
                // `_held` drops here, before any Python code of the plugin runs.
            };
            if !forced && self.retired.load(Ordering::SeqCst) {
                return self.stopped();
            }
            let ctx = crate::plugins::PluginCtx::new(&self.plugin, self.generation);
            crate::plugins::run_with_ctx(&ctx, || call(object.bind(py))).map_err(|err| vfs_error(py, &err))
        })
    }
}

/// The failure a Python exception stands for. One that is not an ordinary answer about a file is printed in full.
fn vfs_error(py: Python<'_>, err: &PyErr) -> VfsError {
    if err.is_instance_of::<PyFileNotFoundError>(py) {
        VfsError::NotFound
    } else if err.is_instance_of::<PyPermissionError>(py) {
        VfsError::PermissionDenied
    } else if err.is_instance_of::<PyNotImplementedError>(py) {
        VfsError::Unsupported
    } else {
        err.print(py);
        VfsError::Other(err.to_string())
    }
}

/// A plugin's object serving one scheme.
pub struct PythonProvider {
    shared: Arc<Shared>,
    object: Py<PyAny>,
    capabilities: Capabilities,
    /// Whether the filesystem can name paths, so one that cannot is never waited for to say so.
    has_local_paths: bool,
    /// Whether the filesystem can say more of a file at any location, through `enrich`.
    has_enrichment: bool,
}

impl PythonProvider {
    /// The provider that calls `object`, which must have `list`, `stat` and `open`.
    pub fn new(py: Python<'_>, plugin: &str, generation: u64, object: Py<PyAny>) -> PyResult<Self> {
        let bound = object.bind(py);
        for method in ["list", "stat", "open"] {
            if !bound.hasattr(method)? {
                return Err(PyValueError::new_err(format!("the filesystem has no {method} method")));
            }
        }
        let capabilities = Capabilities {
            watch: bound.hasattr("watch")?,
            delete: bound.hasattr("delete")?,
            set_mode: bound.hasattr("set_mode")?,
            edit_tags: bound.hasattr("set_tags")?,
            edit_performers: bound.hasattr("set_performers")?,
            edit_properties: bound.hasattr("set_properties")?,
            remote_cover: bound.hasattr("remote_cover")?,
        };
        let shared = Arc::new(Shared {
            plugin: plugin.to_owned(),
            generation,
            lock: Reentrant::default(),
            retired: AtomicBool::new(false),
        });
        let has_local_paths = bound.hasattr("local_path")?;
        let has_enrichment = bound.hasattr("enrich")?;
        Ok(Self { shared, object, capabilities, has_local_paths, has_enrichment })
    }

    /// Stops all further calls, for a plugin that is being unloaded. Returns at once; threads waiting on
    /// this filesystem are woken so they abandon rather than pile up behind a hung call.
    pub fn retire(&self) {
        self.shared.retired.store(true, Ordering::SeqCst);
        self.shared.lock.wake_all();
    }

    /// Calls a method the filesystem may leave out. `None` if it has none by that name.
    fn optional<T>(
        &self,
        method: &str,
        call: impl FnOnce(&Bound<'_, PyAny>) -> PyResult<T>,
    ) -> Result<Option<T>, VfsError> {
        self.shared.call(&self.object, |object| {
            if !object.hasattr(method)? {
                return Ok(None);
            }
            call(object).map(Some)
        })
    }
}

/// The value of an optional provider method whose trait signature can only answer `Option` (`local_path`,
/// `free_space`, `remote_cover`, a watch): a Python exception is logged with the plugin and method named,
/// never silently swallowed. Silent `None` is reserved for the genuinely optional answers — the method is
/// absent, or the plugin itself returned `None` (no cover image, no local path, no free-space figure).
fn optional_value<T>(plugin: &str, method: &str, result: Result<Option<T>, VfsError>) -> Option<T> {
    match result {
        Ok(value) => value,
        Err(err) => {
            eprintln!("rsimgv: plugin {plugin}: {method}: {err}");
            None
        }
    }
}

/// The value of `key` in the dictionary `file`, if it has one that is not `None`.
fn field<'py, T>(file: &Bound<'py, PyDict>, key: &str) -> PyResult<Option<T>>
where
    T: for<'a> FromPyObject<'a, 'py>,
{
    match file.get_item(key)? {
        Some(value) if !value.is_none() => value
            .extract::<T>()
            .map(Some)
            .map_err(|_| PyValueError::new_err(format!("the file's {key:?} is of the wrong type"))),
        _ => Ok(None),
    }
}

/// What a filesystem says of a file. `name` is used when it does not name the file, as `stat` need not.
fn metadata(file: &Bound<'_, PyAny>, name: Option<std::ffi::OsString>) -> PyResult<Metadata> {
    let file = file.cast::<PyDict>().map_err(|_| PyValueError::new_err("a file must be described by a dictionary"))?;
    let name = match field::<String>(file, "name")? {
        Some(name) => name.into(),
        None => name.ok_or_else(|| PyValueError::new_err("a listed file needs a name"))?,
    };
    let text = name.to_string_lossy().into_owned();
    // A name with a slash would lead somewhere other than the folder being listed.
    if text.contains('/') || text == ".." || text == "." {
        return Err(PyValueError::new_err(format!("{text:?} cannot be a file's name")));
    }
    let is_symlink = field::<bool>(file, "is_symlink")?.unwrap_or(false);
    // A symlink is a symlink whatever it points at, directory included.
    let kind = if is_symlink {
        FileKind::Symlink
    } else if field::<bool>(file, "is_dir")?.unwrap_or(false) {
        FileKind::Directory
    } else {
        FileKind::File
    };
    // Times may be given as whole or fractional seconds.
    let time = |key: &str| field::<f64>(file, key).map(|time| time.map(|seconds| seconds as i64));
    Ok(Metadata {
        display_name: field(file, "display_name")?.unwrap_or_else(|| text.clone()),
        hidden: field(file, "hidden")?.unwrap_or_else(|| text.starts_with('.')),
        name,
        kind,
        is_symlink,
        size: field(file, "size")?.unwrap_or(0),
        modified: time("modified")?,
        accessed: time("accessed")?,
        created: time("created")?,
        content_type: field(file, "content_type")?,
        icon_names: Vec::new(),
        mode: field::<u32>(file, "mode")?.map(|mode| mode & 0o7777),
        owner: field(file, "owner")?,
        group: field(file, "group")?,
        group_id: None,
        symlink_target: field(file, "symlink_target")?,
        location: None,
        tags: field(file, "tags")?.unwrap_or_default(),
        rating: field::<i64>(file, "rating")?.map(|rating| rating.clamp(1, 100) as u8),
        performers: field(file, "performers")?.unwrap_or_default(),
        title: field(file, "title")?,
    })
}

/// What a filesystem's `enrich` or `enrich_many` gave of a file, as an `Enrichment`.
fn enrichment(enriched: &Bound<'_, PyDict>) -> PyResult<Enrichment> {
    Ok(Enrichment {
        tags: field(enriched, "tags")?.unwrap_or_default(),
        performers: field(enriched, "performers")?.unwrap_or_default(),
        rating: field::<i64>(enriched, "rating")?.map(|rating| rating.clamp(1, 100) as u8),
        views: field::<u64>(enriched, "views")?.unwrap_or(0),
        watched_seconds: field::<f64>(enriched, "watched_seconds")?.unwrap_or(0.0),
        title: field(enriched, "title")?,
    })
}

impl Provider for PythonProvider {
    fn capabilities(&self) -> Capabilities {
        self.capabilities
    }

    fn list(&self, dir: &Location, cancel: &Cancel, batch: &mut dyn FnMut(Vec<Metadata>)) -> Result<(), VfsError> {
        use gtk::gio::prelude::CancellableExt;

        self.shared.call(&self.object, |object| {
            let files = object.call_method1("list", (dir.uri(),))?;
            let mut pending = Vec::new();
            for file in files.try_iter()? {
                if cancel.is_cancelled() {
                    return Ok(());
                }
                pending.push(metadata(&file?, None)?);
                if pending.len() == BATCH_SIZE {
                    batch(std::mem::take(&mut pending));
                }
            }
            if !pending.is_empty() {
                batch(pending);
            }
            Ok(())
        })
    }

    fn stat(&self, location: &Location) -> Result<Metadata, VfsError> {
        self.shared.call(&self.object, |object| {
            let file = object.call_method1("stat", (location.uri(),))?;
            // A root has no name of its own.
            metadata(&file, Some(location.file_name().unwrap_or_default()))
        })
    }

    fn open(&self, location: &Location) -> Result<Box<dyn ReadSeek>, VfsError> {
        let file = self.shared.call(&self.object, |object| Ok(object.call_method1("open", (location.uri(),))?.unbind()))?;
        Ok(Box::new(PythonFile { shared: self.shared.clone(), file, leftover: Vec::new() }))
    }

    fn properties(&self, location: &Location) -> Result<Vec<PropertyGroup>, VfsError> {
        let groups = self.optional("properties", |object| {
            let mut groups = Vec::new();
            for group in object.call_method1("properties", (location.uri(),))?.try_iter()? {
                let (title, rows) = group?.extract::<(String, Vec<(String, String)>)>()?;
                groups.push(PropertyGroup { title, rows });
            }
            Ok(groups)
        })?;
        Ok(groups.unwrap_or_default())
    }

    fn tags(&self, location: &Location) -> Result<Vec<String>, VfsError> {
        match self.optional("tags", |object| object.call_method1("tags", (location.uri(),))?.extract::<Vec<String>>())? {
            Some(tags) => Ok(tags),
            None => Ok(self.stat(location)?.tags),
        }
    }

    fn available_tags(&self, location: &Location) -> Result<Vec<String>, VfsError> {
        match self.optional("available_tags", |object| {
            object.call_method1("available_tags", (location.uri(),))?.extract::<Vec<String>>()
        })? {
            Some(tags) => Ok(tags),
            None => self.tags(location),
        }
    }

    fn set_tags(&self, location: &Location, tags: &[String]) -> Result<(), VfsError> {
        self.optional("set_tags", |object| object.call_method1("set_tags", (location.uri(), tags.to_vec())).map(|_| ()))?
            .ok_or(VfsError::Unsupported)
    }

    fn performers(&self, location: &Location) -> Result<Vec<String>, VfsError> {
        match self.optional("performers", |object| {
            object.call_method1("performers", (location.uri(),))?.extract::<Vec<String>>()
        })? {
            Some(performers) => Ok(performers),
            None => Ok(self.stat(location)?.performers),
        }
    }

    fn available_performers(&self, location: &Location) -> Result<Vec<String>, VfsError> {
        match self.optional("available_performers", |object| {
            object.call_method1("available_performers", (location.uri(),))?.extract::<Vec<String>>()
        })? {
            Some(performers) => Ok(performers),
            None => self.performers(location),
        }
    }

    fn set_performers(&self, location: &Location, performers: &[String]) -> Result<(), VfsError> {
        self.optional("set_performers", |object| {
            object.call_method1("set_performers", (location.uri(), performers.to_vec())).map(|_| ())
        })?
        .ok_or(VfsError::Unsupported)
    }

    fn editable_properties(&self, location: &Location) -> Result<Vec<EditableProperty>, VfsError> {
        let properties = self.optional("editable_properties", |object| {
            let mut properties = Vec::new();
            for property in object.call_method1("editable_properties", (location.uri(),))?.try_iter()? {
                let property = property?;
                let property = property.cast::<PyDict>().map_err(|_| PyValueError::new_err("an editable property must be a dictionary"))?;
                let key: String = field(property, "key")?.unwrap_or_default();
                if key.is_empty() {
                    continue;
                }
                let label: String = field(property, "label")?.unwrap_or_else(|| key.clone());
                // A bool property's value may be given as one, or as the text `true` or `false`.
                let value = match property.get_item("value")? {
                    Some(value) if value.is_none() => String::new(),
                    Some(value) => match value.extract::<bool>() {
                        Ok(on) => if on { "true" } else { "false" }.to_owned(),
                        Err(_) => value.extract::<String>().unwrap_or_default(),
                    },
                    None => String::new(),
                };
                let kind = match field::<String>(property, "kind")?.as_deref() {
                    Some("multiline") => PropertyKind::Multiline,
                    Some("bool") => PropertyKind::Bool,
                    _ => PropertyKind::Text,
                };
                properties.push(EditableProperty { key, label, value, kind });
            }
            Ok(properties)
        })?;
        properties.ok_or(VfsError::Unsupported)
    }

    fn set_properties(&self, location: &Location, properties: &[(String, String)]) -> Result<(), VfsError> {
        self.optional("set_properties", |object| {
            let given = pyo3::types::PyDict::new(object.py());
            for (key, value) in properties {
                given.set_item(key, value)?;
            }
            object.call_method1("set_properties", (location.uri(), given)).map(|_| ())
        })?
        .ok_or(VfsError::Unsupported)
    }

    fn remote_cover(&self, location: &Location) -> Option<Vec<u8>> {
        if !self.capabilities.remote_cover {
            return None;
        }
        let result = self.optional("remote_cover", |object| {
            let image = object.call_method1("remote_cover", (location.uri(),))?;
            if image.is_none() {
                return Ok(None);
            }
            Ok(Some(image.extract::<Vec<u8>>()?))
        });
        optional_value(&self.shared.plugin, "remote_cover", result).flatten()
    }

    fn set_remote_cover(&self, location: &Location, image: &[u8]) -> Result<(), VfsError> {
        self.optional("set_remote_cover", |object| {
            object.call_method1("set_remote_cover", (location.uri(), pyo3::types::PyBytes::new(object.py(), image))).map(|_| ())
        })?
        .ok_or(VfsError::Unsupported)
    }

    fn has_enrich(&self) -> bool {
        self.has_enrichment
    }

    fn enrich(&self, location: &Location) -> Result<Option<Enrichment>, VfsError> {
        if !self.has_enrichment {
            return Ok(None);
        }
        let found = self.optional("enrich", |object| {
            let enriched = object.call_method1("enrich", (location.uri(),))?;
            if enriched.is_none() {
                return Ok(None);
            }
            let enriched = enriched.cast::<PyDict>()?;
            Ok(Some(enrichment(enriched)?))
        })?;
        Ok(found.flatten())
    }

    fn enrich_many(&self, locations: &[Location]) -> Result<Vec<Option<Enrichment>>, VfsError> {
        if !self.has_enrichment {
            return Ok(vec![None; locations.len()]);
        }
        let uris: Vec<String> = locations.iter().map(|location| location.uri().to_owned()).collect();
        let batched = self.optional("enrich_many", |object| {
            let found = object.call_method1("enrich_many", (uris.clone(),))?;
            if found.is_none() {
                return Ok(None);
            }
            let found = found.cast::<PyDict>()?;
            let mut enrichments = Vec::with_capacity(uris.len());
            for uri in &uris {
                match found.get_item(uri)? {
                    Some(enriched) if !enriched.is_none() => enrichments.push(Some(enrichment(enriched.cast::<PyDict>()?)?)),
                    _ => enrichments.push(None),
                }
            }
            Ok(Some(enrichments))
        })?;
        match batched {
            Some(Some(enrichments)) => Ok(enrichments),
            // No batched method, or it declined: each file on its own, as `enrich` asks.
            _ => locations.iter().map(|location| self.enrich(location)).collect(),
        }
    }

    fn local_path(&self, location: &Location) -> Option<PathBuf> {
        if !self.has_local_paths {
            return None;
        }
        let result = self.optional("local_path", |object| {
            object.call_method1("local_path", (location.uri(),))?.extract::<Option<PathBuf>>()
        });
        optional_value(&self.shared.plugin, "local_path", result).flatten()
    }

    fn delete(&self, location: &Location) -> Result<(), VfsError> {
        self.optional("delete", |object| object.call_method1("delete", (location.uri(),)).map(|_| ()))?
            .ok_or(VfsError::Unsupported)
    }

    fn set_mode(&self, location: &Location, mode: u32) -> Result<(), VfsError> {
        self.optional("set_mode", |object| object.call_method1("set_mode", (location.uri(), mode)).map(|_| ()))?
            .ok_or(VfsError::Unsupported)
    }

    fn free_space(&self, location: &Location) -> Option<u64> {
        let result = self.optional("free_space", |object| {
            object.call_method1("free_space", (location.uri(),))?.extract::<Option<u64>>()
        });
        optional_value(&self.shared.plugin, "free_space", result).flatten()
    }

    fn watch(&self, dir: &Location, sink: ChangeSink) -> Option<WatchGuard> {
        if !self.capabilities.watch {
            return None;
        }
        if let Err(err) = self.shared.call(&self.object, |object| object.call_method1("watch", (dir.uri(),)).map(|_| ())) {
            eprintln!("rsimgv: plugin {}: watch {}: {err}", self.shared.plugin, dir.uri());
            return None;
        }
        static WATCHES: AtomicU64 = AtomicU64::new(0);
        let id = WATCHES.fetch_add(1, Ordering::Relaxed);
        register_sink(id, dir.clone(), sink);
        let (shared, object, dir) = (self.shared.clone(), Python::attach(|py| self.object.clone_ref(py)), dir.clone());
        Some(Box::new(Watching { id, shared, object, dir }))
    }
}

/// A watch a plugin's filesystem was asked for, ended when this is dropped.
struct Watching {
    id: u64,
    shared: Arc<Shared>,
    object: Py<PyAny>,
    dir: Location,
}

impl Drop for Watching {
    fn drop(&mut self) {
        unregister_sink(self.id);
        // Always attempt the unwatch, even for a retired plugin (whose ordinary calls now abandon): the
        // plugin must be told to stop reporting, or its watcher leaks past unload.
        let _ = self.shared.call_forced(&self.object, |object| {
            if object.hasattr("unwatch")? {
                object.call_method1("unwatch", (self.dir.uri(),))?;
            }
            Ok(())
        });
    }
}

/// A change sink held process-wide. Sinks are only ever *called* on the main thread (`deliver_changes`),
/// which is what the `ChangeSink` contract already promises them; the wrapper therefore only bridges the
/// `Rc` across threads for registration from any thread, never for concurrent calls.
struct SinkCell(ChangeSink);

unsafe impl Send for SinkCell {}
unsafe impl Sync for SinkCell {}

struct SinkEntry {
    id: u64,
    dir: Location,
    sink: SinkCell,
}

/// Where the changes of each watched folder are reported. Process-wide, so a watch created from a worker
/// thread receives changes on the main thread like any other.
static SINKS: std::sync::LazyLock<Mutex<Vec<SinkEntry>>> = std::sync::LazyLock::new(|| Mutex::new(Vec::new()));

fn register_sink(id: u64, dir: Location, sink: ChangeSink) {
    SINKS.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).push(SinkEntry { id, dir, sink: SinkCell(sink) });
}

fn unregister_sink(id: u64) {
    SINKS.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).retain(|entry| entry.id != id);
}

/// Every sink `change` concerns — the folder itself and its parent — each distinct sink once, however many
/// watches registered it.
fn matching_sinks(change: &Change) -> Vec<ChangeSink> {
    let subject = match change {
        Change::Added(location) | Change::Changed(location) | Change::Removed(location) => location,
        Change::Unmounted(location) => location,
        Change::Moved { from, .. } => from,
    };
    let folder = subject.parent();
    let sinks = SINKS.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let matched: Vec<ChangeSink> = sinks
        .iter()
        .filter(|entry| entry.dir == *subject || Some(&entry.dir) == folder.as_ref())
        .map(|entry| entry.sink.0.clone())
        .collect();
    dedupe_sinks(matched)
}

fn dedupe_sinks(sinks: Vec<ChangeSink>) -> Vec<ChangeSink> {
    let mut seen: Vec<*const ()> = Vec::new();
    let mut kept = Vec::new();
    for sink in sinks {
        let identity = std::rc::Rc::as_ptr(&sink) as *const ();
        if !seen.contains(&identity) {
            seen.push(identity);
            kept.push(sink);
        }
    }
    kept
}

/// The bound on queued change reports, and how many one idle tick delivers.
const NOTIFY_CAPACITY: usize = 10_000;
const DELIVER_BUDGET: usize = 512;

fn change_key(change: &Change) -> (u8, String, String) {
    match change {
        Change::Added(location) => (0, location.uri().to_owned(), String::new()),
        Change::Changed(location) => (1, location.uri().to_owned(), String::new()),
        Change::Removed(location) => (2, location.uri().to_owned(), String::new()),
        Change::Unmounted(location) => (3, location.uri().to_owned(), String::new()),
        Change::Moved { from, to } => (4, from.uri().to_owned(), to.uri().to_owned()),
    }
}

/// Changes plugins have reported from any thread, waiting for the main thread: bounded, with an identical
/// report for a path coalesced while one is already queued, and drained a budget at a time so a chatty
/// plugin reprograms no freeze into the GTK thread (later ticks take the rest).
#[derive(Default)]
struct NotifyQueue {
    queue: std::collections::VecDeque<Change>,
    present: std::collections::HashSet<(u8, String, String)>,
    dropped: u64,
}

impl NotifyQueue {
    /// Queues `change`; `false` if an identical report is already queued (coalesced) or the queue is full
    /// (dropped and counted, never grown without bound).
    fn push(&mut self, change: Change) -> bool {
        self.push_capped(change, NOTIFY_CAPACITY)
    }

    fn push_capped(&mut self, change: Change, capacity: usize) -> bool {
        let key = change_key(&change);
        if self.present.contains(&key) {
            return false;
        }
        if self.queue.len() >= capacity {
            self.dropped += 1;
            return false;
        }
        self.present.insert(key);
        self.queue.push_back(change);
        true
    }

    fn drain_budget(&mut self, budget: usize) -> Vec<Change> {
        let mut batch = Vec::new();
        while batch.len() < budget {
            match self.queue.pop_front() {
                Some(change) => {
                    self.present.remove(&change_key(&change));
                    batch.push(change);
                }
                None => break,
            }
        }
        batch
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.queue.len()
    }
}

static NOTIFIED: std::sync::LazyLock<Mutex<NotifyQueue>> = std::sync::LazyLock::new(|| Mutex::new(NotifyQueue::default()));

/// Gives the changes plugins have reported to every watch they concern. For the main thread. Drains at most
/// a budget per call (one 50 ms pump tick); the rest wait for the next tick.
pub fn deliver_changes() {
    let changes = {
        let mut queue = NOTIFIED.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        queue.drain_budget(DELIVER_BUDGET)
    };
    for change in changes {
        for sink in matching_sinks(&change) {
            sink(change.clone());
        }
    }
}

/// A file a plugin's filesystem has opened.
struct PythonFile {
    shared: Arc<Shared>,
    file: Py<PyAny>,
    /// Bytes a plugin returned beyond what a read asked for, served on the next reads: an over-read is
    /// never silently dropped (and is discarded by a seek, which moves away from it).
    leftover: Vec<u8>,
}

/// Copies as much of `leftover` followed by `data` into `buffer` as fits, keeping the excess buffered for
/// the next read. Returns the count copied.
fn serve_bytes(leftover: &mut Vec<u8>, data: Vec<u8>, buffer: &mut [u8]) -> usize {
    let mut combined = std::mem::take(leftover);
    combined.extend_from_slice(&data);
    let count = combined.len().min(buffer.len());
    buffer[..count].copy_from_slice(&combined[..count]);
    *leftover = combined[count..].to_vec();
    count
}

impl Read for PythonFile {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        if !self.leftover.is_empty() {
            return Ok(serve_bytes(&mut self.leftover, Vec::new(), buffer));
        }
        let data = self
            .shared
            .call(&self.file, |file| {
                let data = file.call_method1("read", (buffer.len(),))?;
                let data = data.cast::<PyBytes>().map_err(|_| PyValueError::new_err("read must return bytes"))?;
                Ok(data.as_bytes().to_vec())
            })
            .map_err(std::io::Error::other)?;
        Ok(serve_bytes(&mut self.leftover, data, buffer))
    }
}

impl Seek for PythonFile {
    fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
        let (offset, whence) = match to {
            SeekFrom::Start(offset) => (i64::try_from(offset).map_err(std::io::Error::other)?, 0),
            SeekFrom::Current(offset) => (offset, 1),
            SeekFrom::End(offset) => (offset, 2),
        };
        self.leftover.clear();
        self.shared
            .call(&self.file, |file| {
                file.call_method1("seek", (offset, whence))?;
                file.call_method0("tell")?.extract::<u64>()
            })
            .map_err(std::io::Error::other)
    }
}

impl Drop for PythonFile {
    fn drop(&mut self) {
        // Attempted even when retired: a stopped plugin's files must still be closed.
        let _ = self.shared.call_forced(&self.file, |file| {
            if file.hasattr("close")? {
                file.call_method0("close")?;
            }
            Ok(())
        });
    }
}

/// The most one `VfsFile.read` call materialises, whether asked for by size or as the rest of the file.
const READ_ALL_CAP: usize = 32 * 1024 * 1024;

/// Reads up to `limit` bytes from `reader` in chunks. With `refuse_excess`, a file longer than the limit is
/// an explicit error instead of a silent truncation.
fn read_limited<R: Read>(reader: &mut R, limit: usize, refuse_excess: bool) -> std::io::Result<Vec<u8>> {
    let mut data = Vec::new();
    let mut chunk = [0u8; 64 * 1024];
    loop {
        if data.len() >= limit {
            if refuse_excess {
                let mut probe = [0u8; 1];
                if reader.read(&mut probe)? > 0 {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        format!("the file is larger than {limit} bytes; read it in parts with an explicit size"),
                    ));
                }
            }
            break;
        }
        let want = (limit - data.len()).min(chunk.len());
        let got = reader.read(&mut chunk[..want])?;
        if got == 0 {
            break;
        }
        data.extend_from_slice(&chunk[..got]);
    }
    Ok(data)
}

/// A file of any location, as `rsimgv.vfs.open` gives it to a plugin.
#[pyclass]
struct VfsFile {
    file: Mutex<Option<Box<dyn ReadSeek>>>,
}

impl VfsFile {
    /// Runs `work` on the open file with the interpreter released, since reading may take a while.
    fn with<T: Send>(
        &self,
        py: Python<'_>,
        work: impl FnOnce(&mut Box<dyn ReadSeek>) -> std::io::Result<T> + Send,
    ) -> PyResult<T> {
        py.detach(|| {
            let mut file = self.file.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            match file.as_mut() {
                Some(file) => work(file).map_err(|err| PyOSError::new_err(err.to_string())),
                None => Err(PyValueError::new_err("the file is closed")),
            }
        })
    }
}

#[pymethods]
impl VfsFile {
    /// Reads `size` bytes, or fewer at the end. A negative size or `None` reads the rest, in chunks and up
    /// to `READ_ALL_CAP` bytes: beyond that the read is refused explicitly rather than materialising a
    /// whole huge file in memory at once — pass a size and read in parts.
    #[pyo3(signature = (size=None))]
    fn read<'py>(&self, py: Python<'py>, size: Option<i64>) -> PyResult<Bound<'py, PyBytes>> {
        let data = self.with(py, move |file| match size.and_then(|size| u64::try_from(size).ok()) {
            Some(size) => {
                if size > READ_ALL_CAP as u64 {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        format!("asked to read {size} bytes in one call; read in parts of at most {READ_ALL_CAP}"),
                    ));
                }
                read_limited(file, size as usize, false)
            }
            None => read_limited(file, READ_ALL_CAP, true),
        })?;
        Ok(PyBytes::new(py, &data))
    }

    #[pyo3(signature = (offset, whence=0))]
    fn seek(&self, py: Python<'_>, offset: i64, whence: u8) -> PyResult<u64> {
        let to = match whence {
            0 => SeekFrom::Start(u64::try_from(offset).map_err(|_| PyValueError::new_err("negative seek position"))?),
            1 => SeekFrom::Current(offset),
            2 => SeekFrom::End(offset),
            _ => return Err(PyValueError::new_err("whence must be 0, 1 or 2")),
        };
        self.with(py, move |file| file.seek(to))
    }

    fn tell(&self, py: Python<'_>) -> PyResult<u64> {
        self.with(py, |file| file.stream_position())
    }

    fn readable(&self) -> bool {
        true
    }

    fn seekable(&self) -> bool {
        true
    }

    fn close(&self, py: Python<'_>) {
        py.detach(|| {
            self.file.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).take();
        });
    }

    fn __enter__(slf: Py<Self>) -> Py<Self> {
        slf
    }

    #[pyo3(signature = (*_exception))]
    fn __exit__(&self, py: Python<'_>, _exception: &Bound<'_, pyo3::types::PyTuple>) {
        self.close(py);
    }
}

fn location(uri: &str) -> PyResult<Location> {
    Location::parse(uri).ok_or_else(|| PyValueError::new_err(format!("{uri:?} is not a location")))
}

fn os_error(err: VfsError) -> PyErr {
    match err {
        VfsError::NotFound => PyFileNotFoundError::new_err(err.to_string()),
        VfsError::PermissionDenied => PyPermissionError::new_err(err.to_string()),
        other => PyOSError::new_err(other.to_string()),
    }
}

/// Opens the file at any location for reading, such as the archive a container's filesystem reads from.
#[pyfunction]
fn open(py: Python<'_>, uri: &str) -> PyResult<VfsFile> {
    let location = location(uri)?;
    let file = py.detach(|| vfs::blocking::open(&location)).map_err(os_error)?;
    Ok(VfsFile { file: Mutex::new(Some(file)) })
}

/// What the file at any location is, as a dictionary like those a filesystem gives.
#[pyfunction]
fn stat<'py>(py: Python<'py>, uri: &str) -> PyResult<Bound<'py, PyDict>> {
    let location = location(uri)?;
    let file = py.detach(|| vfs::blocking::stat(&location)).map_err(os_error)?;
    let result = PyDict::new(py);
    result.set_item("name", file.name.to_string_lossy())?;
    result.set_item("is_dir", file.is_dir())?;
    result.set_item("size", file.size)?;
    result.set_item("modified", file.modified)?;
    result.set_item("tags", file.tags)?;
    result.set_item("performers", file.performers)?;
    result.set_item("rating", file.rating)?;
    result.set_item("title", file.title)?;
    Ok(result)
}

/// The URI of a container and the path inside it that a URI names.
#[pyfunction]
fn split(uri: &str) -> PyResult<(String, String)> {
    location(uri)?
        .split_container()
        .map(|(outer, inner)| (outer.uri().to_owned(), inner))
        .ok_or_else(|| PyValueError::new_err(format!("{uri:?} is not inside a container")))
}

/// Reports a change to a file of a watched folder. `kind` is `added`, `changed`, `removed`, `moved` (which needs `to`)
/// or `unmounted`. Safe to call from any thread.
#[pyfunction]
#[pyo3(signature = (uri, kind, to=None))]
fn notify(uri: &str, kind: &str, to: Option<&str>) -> PyResult<()> {
    let subject = location(uri)?;
    let change = match kind {
        "added" => Change::Added(subject),
        "changed" => Change::Changed(subject),
        "removed" => Change::Removed(subject),
        "unmounted" => Change::Unmounted(subject),
        "moved" => {
            let to = to.ok_or_else(|| PyValueError::new_err("a move needs the new location"))?;
            Change::Moved { from: subject, to: location(to)? }
        }
        _ => return Err(PyValueError::new_err(format!("no kind of change named {kind:?}"))),
    };
    NOTIFIED.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).push(change);
    Ok(())
}


/// The `rsimgv.vfs` module.
pub fn module(py: Python<'_>) -> PyResult<Bound<'_, PyModule>> {
    let module = PyModule::new(py, "rsimgv.vfs")?;
    module.add_class::<VfsFile>()?;
    module.add_function(wrap_pyfunction!(open, &module)?)?;
    module.add_function(wrap_pyfunction!(stat, &module)?)?;
    module.add_function(wrap_pyfunction!(split, &module)?)?;
    module.add_function(wrap_pyfunction!(notify, &module)?)?;
    Ok(module)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A filesystem of one folder holding one file, written in Python.
    const FILESYSTEM: &std::ffi::CStr = c"
import io

class Memory:
    def list(self, uri):
        yield {'name': 'a.txt', 'size': 5, 'modified': 12.5}
        yield {'name': 'sub', 'is_dir': True}

    def stat(self, uri):
        if uri.endswith('missing'):
            raise FileNotFoundError(uri)
        if uri.endswith('locked'):
            raise PermissionError(uri)
        return {'size': 5}

    def open(self, uri):
        return io.BytesIO(b'hello')

    def properties(self, uri):
        return [('Group', [('Name', 'value')])]
";

    fn provider() -> PythonProvider {
        Python::attach(|py| {
            let module = PyModule::from_code(py, FILESYSTEM, c"memory.py", c"memory_filesystem").unwrap();
            let object = module.getattr("Memory").unwrap().call0().unwrap().unbind();
            PythonProvider::new(py, "test.memory", 1, object).unwrap()
        })
    }

    #[test]
    fn a_python_filesystem_lists_reads_and_says_why_it_cannot() {
        let provider = provider();
        let root = Location::from_uri("memory:///").unwrap();
        let mut listed = Vec::new();
        provider.list(&root, &Cancel::new(), &mut |batch| listed.extend(batch)).unwrap();
        assert_eq!(listed.len(), 2);
        assert_eq!((listed[0].display_name.as_str(), listed[0].size, listed[0].modified), ("a.txt", 5, Some(12)));
        assert!(listed[1].is_dir());

        let file = root.join("a.txt");
        assert_eq!(provider.stat(&file).unwrap().name, "a.txt");
        assert_eq!(provider.stat(&root.join("missing")), Err(VfsError::NotFound));
        assert_eq!(provider.stat(&root.join("locked")), Err(VfsError::PermissionDenied));

        let mut open = provider.open(&file).unwrap();
        open.seek(SeekFrom::Start(1)).unwrap();
        let mut text = String::new();
        open.read_to_string(&mut text).unwrap();
        assert_eq!(text, "ello");

        let group = PropertyGroup { title: "Group".to_owned(), rows: vec![("Name".to_owned(), "value".to_owned())] };
        assert_eq!(provider.properties(&file), Ok(vec![group]));

        assert_eq!(provider.capabilities(), Capabilities::default());
        assert_eq!(provider.delete(&file), Err(VfsError::Unsupported));
        provider.retire();
        assert!(matches!(provider.stat(&file), Err(VfsError::Unavailable(_))));
    }

    /// The bundled zip plugin's filesystem, over a real archive holding a folder and an archive of its own.
    #[test]
    fn the_zip_plugin_reads_an_archive_through_the_virtual_filesystem() {
        let archive = std::env::temp_dir().join(format!("rsimgv-zip-{}.zip", std::process::id()));
        let provider = Python::attach(|py| {
            api::install(py).unwrap();
            let write = c"
import io, zipfile
def write(path):
    inner = io.BytesIO()
    with zipfile.ZipFile(inner, 'w') as z:
        z.writestr('page.png', b'inside two')
    with zipfile.ZipFile(path, 'w', zipfile.ZIP_DEFLATED) as z:
        z.writestr('chapter/page.png', b'inside one')
        z.writestr('nested.zip', inner.getvalue())
";
            let writer = PyModule::from_code(py, write, c"write.py", c"zip_writer").unwrap();
            writer.getattr("write").unwrap().call1((archive.to_string_lossy().into_owned(),)).unwrap();
            let source = std::ffi::CString::new(include_str!("../../../data/plugins/au.topher.zip-archives/plugin.py")).unwrap();
            let plugin = PyModule::from_code(py, &source, c"plugin.py", c"zip_plugin").unwrap();
            let object = plugin.getattr("ZipFilesystem").unwrap().call0().unwrap().unbind();
            Arc::new(PythonProvider::new(py, "au.topher.zip-archives", 1, object).unwrap())
        });
        vfs::register("zip", provider.clone());

        let root = Location::container("zip", &Location::local(&archive));
        let mut names = Vec::new();
        provider.list(&root, &Cancel::new(), &mut |batch| names.extend(batch.into_iter().map(|file| file.display_name))).unwrap();
        assert_eq!(names, ["chapter", "nested.zip"]);
        assert!(vfs::blocking::stat(&root).unwrap().is_dir());
        assert_eq!(vfs::blocking::read(&root.join("chapter").join("page.png")).unwrap(), b"inside one");
        // An archive inside the archive is read through the same filesystem, from within one of its own calls.
        let nested = Location::container("zip", &root.join("nested.zip"));
        assert_eq!(vfs::blocking::read(&nested.join("page.png")).unwrap(), b"inside two");

        provider.retire();
        vfs::unregister("zip");
        let _ = std::fs::remove_file(&archive);
    }

    #[test]
    fn the_lock_can_be_taken_again_by_its_holder_only() {
        let lock = Arc::new(Reentrant::default());
        let first = lock.lock();
        let second = lock.lock();
        let other = {
            let lock = lock.clone();
            std::thread::spawn(move || drop(lock.lock()))
        };
        drop(second);
        assert!(!other.is_finished());
        drop(first);
        other.join().unwrap();
    }

    #[test]
    fn a_symlink_to_a_directory_is_a_symlink() {
        Python::attach(|py| {
            let file = PyDict::new(py);
            file.set_item("name", "link").unwrap();
            file.set_item("is_dir", true).unwrap();
            file.set_item("is_symlink", true).unwrap();
            let any = file.into_any();
            let described = metadata(&any, None).unwrap();
            assert_eq!(described.kind, FileKind::Symlink);
            assert!(described.is_symlink);
        });
    }

    #[test]
    fn duplicate_sinks_are_delivered_once() {
        use std::cell::Cell;
        use std::rc::Rc;
        let calls = Rc::new(Cell::new(0usize));
        let sink: ChangeSink = {
            let calls = calls.clone();
            Rc::new(move |_| calls.set(calls.get() + 1))
        };
        let other: ChangeSink = Rc::new(|_| {});
        let deduped = dedupe_sinks(vec![sink.clone(), sink.clone(), other]);
        assert_eq!(deduped.len(), 2);
        for sink in &deduped {
            sink(Change::Added(Location::local("/a")));
        }
        assert_eq!(calls.get(), 1);
    }

    #[test]
    fn the_notify_queue_coalesces_bounds_and_drains_in_order() {
        let mut queue = NotifyQueue::default();
        let at = |name: &str| Change::Changed(Location::local(name));
        assert!(queue.push_capped(at("/a"), 3));
        assert!(!queue.push_capped(at("/a"), 3), "an identical queued report coalesces");
        assert!(queue.push_capped(at("/b"), 3));
        assert!(queue.push_capped(at("/c"), 3));
        assert!(!queue.push_capped(at("/d"), 3), "beyond the bound reports drop");
        assert_eq!(queue.dropped, 1);
        assert_eq!(queue.len(), 3);
        // A budget drains the oldest first; a delivered path may be reported again.
        assert_eq!(queue.drain_budget(2), vec![at("/a"), at("/b")]);
        assert!(queue.push_capped(at("/a"), 3));
        assert_eq!(queue.drain_budget(10), vec![at("/c"), at("/a")]);
        assert!(queue.drain_budget(1).is_empty());
    }

    #[test]
    fn a_plugin_over_read_is_served_on_the_next_reads() {
        let mut leftover = Vec::new();
        let mut first = [0u8; 3];
        assert_eq!(serve_bytes(&mut leftover, b"hello".to_vec(), &mut first), 3);
        assert_eq!(&first, b"hel");
        let mut rest = [0u8; 8];
        assert_eq!(serve_bytes(&mut leftover, Vec::new(), &mut rest), 2);
        assert_eq!(&rest[..2], b"lo");
        assert!(leftover.is_empty());
    }

    #[test]
    fn reading_the_rest_refuses_files_past_the_cap() {
        let mut short = std::io::Cursor::new(b"abc".to_vec());
        assert_eq!(read_limited(&mut short, 2, false).unwrap(), b"ab");
        let mut whole = std::io::Cursor::new(b"abc".to_vec());
        assert_eq!(read_limited(&mut whole, 8, true).unwrap(), b"abc");
        let mut big = std::io::Cursor::new(vec![7u8; 64]);
        let err = read_limited(&mut big, 8, true).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
    }
}
