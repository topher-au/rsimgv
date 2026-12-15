//! The Rust side of the settings backend: the state behind the GSettingsBackend object (native/backend.c), the
//! notifications that tell GSettings what changed, the watch on the file for outside edits, and the `extern "C"`
//! functions the C shim calls.
//!
//! Ownership: the object holds the strong reference to the state, given to it as a raw pointer by `Arc::into_raw`, and
//! releases it with `release` when it is finalized. The file watch holds only a `Weak`, so the state is not kept alive by
//! its own monitor.
//!
//! Locking: `State::inner` is locked only for in-memory reads and for the write-and-save step of a change. Notifications
//! are sent after the lock is released, since GSettings may call back into the application.
//!
//! Threads: the backend is used from the main thread, which is where GSettings delivers its notifications.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{c_char, c_void, CStr, CString};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};

use anyhow::Context;
use gio::prelude::*;
use glib::translate::{FromGlibPtrNone, IntoGlibPtr};
use gtk::{gio, glib};

use super::storage::{self, Document};
use crate::storage::media_index::FileLock;

extern "C" {
    /// Creates the GSettingsBackend object around `state`, which it releases with `state_destroy`.
    fn rsimgv_settings_backend_new(
        state: *mut c_void,
        state_destroy: extern "C" fn(*mut c_void),
    ) -> *mut gio::ffi::GSettingsBackend;
}

/// The settings of one file, and what the backend needs to answer GSettings about them.
pub struct State {
    file: PathBuf,
    /// Whether the file was there when this state opened. A file that existed then and is missing at save time
    /// is not silently recreated from the one change being saved (see `apply`); one that was always missing is.
    existed_at_startup: bool,
    /// The key path that the top level of the file is at, ending in `/`.
    root: String,
    inner: Mutex<Inner>,
    /// The GSettingsBackend that notifications are sent through. Zero before it is attached and after it is released.
    backend: AtomicUsize,
    /// Watches the file's parent directory for outside edits to the file. Dropped with the state, which cancels the watch.
    monitor: Mutex<Option<gio::FileMonitor>>,
}

struct Inner {
    document: Document,
    /// Whether the file can be written. A file that did not parse when the backend opened is not overwritten.
    writable: bool,
}

impl State {
    /// The state for the settings in `file`, whose top level is at the key path `root`. A file that cannot be read is
    /// kept as it is, and the settings are read-only.
    pub fn open(file: PathBuf, root: String) -> Self {
        let existed_at_startup = file.exists();
        let (document, writable) = match storage::load(&file, &root) {
            Ok(document) => (document, true),
            Err(err) => {
                eprintln!("rsimgv: the settings are read-only until the file is fixed: {err:#}");
                (Document::default(), false)
            }
        };
        Self {
            file,
            existed_at_startup,
            root,
            inner: Mutex::new(Inner { document, writable }),
            backend: AtomicUsize::new(0),
            monitor: Mutex::new(None),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        // A panic while the lock is held leaves the settings as they were before the change, so the lock is used anyway.
        self.inner.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Records the GSettingsBackend that notifications go through.
    fn attach(&self, backend: *mut gio::ffi::GSettingsBackend) {
        self.backend.store(backend as usize, Ordering::Release);
    }

    /// Stops notifications, before the object that receives them is released.
    fn detach(&self) {
        self.backend.store(0, Ordering::Release);
    }

    /// The value of the GSettings key `key` as `ty`. `None` when no setting is saved, or the saved one does not fit `ty`,
    /// so GSettings uses the schema default.
    pub fn read(&self, key: &str, ty: &glib::VariantTy) -> Option<glib::Variant> {
        let inner = self.lock();
        let variant = storage::to_variant(inner.document.get(key)?, ty);
        if variant.is_none() {
            eprintln!("rsimgv: the saved value of {key} does not fit its type {}; using the default", ty.as_str());
        }
        variant
    }

    pub fn is_writable(&self) -> bool {
        self.lock().writable
    }

    /// Saves `changes` as one write: each is a key with its new value, or `None` to remove it. Returns the keys whose value
    /// changed. The file is read again first, so settings that another instance saved since are kept.
    /// Nothing changes in memory unless the file is written.
    ///
    /// The whole load→merge→save runs under a cross-process lock on `<file>.lock`, with this state's in-memory
    /// lock taken inside it, so another rsimgv process cannot save between the read and the write and have its
    /// settings overwritten by this load. The single-write and batch entry points both come through here, and
    /// neither notifies (a possible callback into the application) while either lock is held.
    fn apply(&self, changes: Vec<(String, Option<glib::Variant>)>) -> anyhow::Result<Vec<String>> {
        let _lock = FileLock::acquire(&self.file);
        let mut inner = self.lock();
        anyhow::ensure!(
            inner.writable,
            "the settings file could not be read, so it is read-only until it parses again"
        );
        // A file that was there at startup and has since gone missing is not recreated from this one change:
        // that would silently drop every other setting the deleted file held. One that was missing at startup
        // too is simply being created by this first save, as before.
        anyhow::ensure!(
            !self.existed_at_startup || self.file.exists(),
            "the settings file {} existed when rsimgv started but is now missing, so the change was not saved",
            self.file.display()
        );
        let mut next = storage::load(&self.file, &self.root)?;
        for (path, value) in changes {
            // A group under the setting's own name, left by hand or by an older file, would take its place in the file.
            let below = format!("{path}/");
            next.retain(|other, _| !other.starts_with(&below));
            match value {
                Some(value) => {
                    let written = storage::from_variant_at(&path, &value);
                    next.insert(path, written);
                }
                None => {
                    next.remove(&path);
                }
            }
        }
        storage::save(&self.file, &next, &self.root)?;
        let changed = changed_paths(&inner.document, &next);
        inner.document = next;
        Ok(changed)
    }

    /// Reads the file again and returns the keys whose value changed. A file that no longer parses leaves the
    /// settings as they are. A file that is gone leaves none, so every setting in it falls back to its default.
    /// A successful read also makes the settings writable again: a file that did not parse when rsimgv started
    /// (and was read-only for that reason) becomes writable once an outside edit makes it parse, without a
    /// restart. The startup existence recorded in `open` is not revised here, so a file that existed at startup
    /// and is now missing still fails `apply`'s check against being recreated from one change.
    fn refresh(&self) -> Vec<String> {
        let mut inner = self.lock();
        let fresh = match storage::load(&self.file, &self.root) {
            Ok(fresh) => fresh,
            Err(err) => {
                eprintln!("rsimgv: keeping the current settings: {err:#}");
                return Vec::new();
            }
        };
        let changed = changed_paths(&inner.document, &fresh);
        inner.document = fresh;
        inner.writable = true;
        changed
    }

    /// Tells GSettings that the keys `changed` have new values, with `origin` (the object that made the change, or
    /// null for an outside edit). GLib passes no origin for a direct write, so a writer is told about its own change
    /// too; the tag is passed on for the writers that do give one.
    fn notify(&self, changed: &[String], origin: *mut c_void) {
        let backend = self.backend.load(Ordering::Acquire) as *mut gio::ffi::GSettingsBackend;
        if backend.is_null() || changed.is_empty() {
            return;
        }
        // GSettings takes a path and the names under it, so keys are grouped by the path they are in.
        let mut groups: BTreeMap<String, Vec<CString>> = BTreeMap::new();
        for key in changed {
            let Some(split) = key.rfind('/') else { continue };
            let (path, name) = key.split_at(split + 1);
            if let Ok(name) = CString::new(name) {
                groups.entry(path.to_owned()).or_default().push(name);
            }
        }
        for (path, names) in groups {
            let Ok(path) = CString::new(path) else { continue };
            let mut items: Vec<*const c_char> = names.iter().map(|name| name.as_ptr()).collect();
            items.push(std::ptr::null());
            unsafe {
                gio::ffi::g_settings_backend_keys_changed(backend, path.as_ptr(), items.as_ptr(), origin);
            }
        }
    }

    /// Reads the file again after an outside edit, and tells GSettings about every setting that changed.
    fn reload(&self) {
        let changed = self.refresh();
        self.notify(&changed, std::ptr::null_mut());
    }
}

/// The keys whose value differs between `old` and `new`, where a value that is missing counts as different.
fn changed_paths(old: &Document, new: &Document) -> Vec<String> {
    let paths: BTreeSet<&String> = old.keys().chain(new.keys()).collect();
    paths.into_iter().filter(|path| old.get(*path) != new.get(*path)).cloned().collect()
}

/// Watches the file of `state`, so an edit made outside the application is picked up.
///
/// The parent directory is monitored, filtered to events naming the settings file, rather than the file
/// itself: a save (ours or anyone else's) replaces the file by renaming a temporary over it, and a watch on
/// the file follows the old inode, so every edit after the first save would go unseen. A directory watch
/// sees each replacement whatever inode the new file has.
pub fn watch(state: &Arc<State>) {
    let Some(name) = state.file.file_name().map(|name| name.to_os_string()) else {
        eprintln!("rsimgv: outside edits to {} are not picked up: it has no file name", state.file.display());
        return;
    };
    let parent = match state.file.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
        _ => PathBuf::from("."),
    };
    let folder = gio::File::for_path(&parent);
    match folder.monitor_directory(gio::FileMonitorFlags::NONE, gio::Cancellable::NONE) {
        Ok(monitor) => {
            let weak: Weak<State> = Arc::downgrade(state);
            monitor.connect_changed(move |_, child, other, event| {
                // A write is read once it is finished, and a file that is gone or recreated is read as it is then.
                let relevant = matches!(
                    event,
                    gio::FileMonitorEvent::ChangesDoneHint
                        | gio::FileMonitorEvent::MovedIn
                        | gio::FileMonitorEvent::Created
                        | gio::FileMonitorEvent::Deleted
                );
                if !relevant {
                    return;
                }
                // Only the settings file itself counts: a save also creates and renames its temporary beside
                // it, and either side of a move naming the file is the replacement being announced.
                let named = |file: &gio::File| file.basename().as_deref() == Some(Path::new(&name));
                if named(child) || other.is_some_and(|other| named(other)) {
                    if let Some(state) = weak.upgrade() {
                        state.reload();
                    }
                }
            });
            *state.monitor.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(monitor);
        }
        Err(err) => eprintln!("rsimgv: outside edits to {} are not picked up: {err}", state.file.display()),
    }
}

/// Creates the GSettingsBackend object for `state`, and attaches it. The state is shared with the object, which releases
/// its reference in `release`.
pub fn create_backend(state: &Arc<State>) -> gio::SettingsBackend {
    let raw = unsafe { rsimgv_settings_backend_new(Arc::into_raw(Arc::clone(state)) as *mut c_void, release) };
    state.attach(raw);
    unsafe { glib::translate::from_glib_full(raw) }
}

/// Called by the object when it is finalized, with the reference it was given.
extern "C" fn release(state: *mut c_void) {
    if state.is_null() {
        return;
    }
    let state = unsafe { Arc::from_raw(state as *const State) };
    state.detach();
    drop(state);
}

/// Runs `body`, and returns `fallback` if it panics, so that no panic unwinds across the C calls into here.
fn guarded<T>(fallback: T, body: impl FnOnce() -> T) -> T {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(body)).unwrap_or_else(|_| {
        eprintln!("rsimgv: the settings backend failed unexpectedly");
        fallback
    })
}

/// The state behind `pointer`, which the object gave out. It is only borrowed, so the object keeps its reference.
unsafe fn state_ref<'a>(pointer: *mut c_void) -> Option<&'a State> {
    (!pointer.is_null()).then(|| &*(pointer as *const State))
}

/// The string at `pointer`, or `None` if it is null.
unsafe fn string_at(pointer: *const c_char) -> Option<String> {
    (!pointer.is_null()).then(|| CStr::from_ptr(pointer).to_string_lossy().into_owned())
}

#[no_mangle]
pub extern "C" fn rsimgv_state_read(
    state: *mut c_void,
    key: *const c_char,
    ty: *const glib::ffi::GVariantType,
) -> *mut glib::ffi::GVariant {
    guarded(std::ptr::null_mut(), || {
        let (Some(state), Some(key)) = (unsafe { state_ref(state) }, unsafe { string_at(key) }) else {
            return std::ptr::null_mut();
        };
        if ty.is_null() {
            return std::ptr::null_mut();
        }
        let ty = unsafe { glib::VariantTy::from_ptr(ty) };
        // The result is a new reference, which GSettings takes ownership of.
        state.read(&key, ty).map_or(std::ptr::null_mut(), |variant| variant.into_glib_ptr())
    })
}

#[no_mangle]
pub extern "C" fn rsimgv_state_get_writable(state: *mut c_void, _key: *const c_char) -> i32 {
    guarded(0, || i32::from(unsafe { state_ref(state) }.is_some_and(State::is_writable)))
}

#[no_mangle]
pub extern "C" fn rsimgv_state_is_writable(state: *mut c_void) -> i32 {
    guarded(0, || i32::from(unsafe { state_ref(state) }.is_some_and(State::is_writable)))
}

/// Saves `value`, which is borrowed, under `key`. Returns 1 if it was saved.
#[no_mangle]
pub extern "C" fn rsimgv_state_write(
    state: *mut c_void,
    key: *const c_char,
    value: *mut glib::ffi::GVariant,
    origin: *mut c_void,
) -> i32 {
    guarded(0, || {
        let (Some(state), Some(key)) = (unsafe { state_ref(state) }, unsafe { string_at(key) }) else {
            return 0;
        };
        if value.is_null() {
            return 0;
        }
        // from_glib_none takes its own reference, so the borrowed value stays with GSettings.
        let value = unsafe { glib::Variant::from_glib_none(value) };
        match state.apply(vec![(key.clone(), Some(value))]) {
            Ok(changed) => {
                state.notify(&changed, origin);
                1
            }
            Err(err) => {
                eprintln!("rsimgv: could not save {key}: {err:#}");
                0
            }
        }
    })
}

/// Saves a batch of values as one write: `keys` are relative to `path` and `values` are borrowed. Both arrays are
/// NULL-terminated. Nothing is saved unless every value is.
#[no_mangle]
pub extern "C" fn rsimgv_state_write_tree(
    state: *mut c_void,
    path: *const c_char,
    keys: *const *const c_char,
    values: *const *mut glib::ffi::GVariant,
    origin: *mut c_void,
) -> i32 {
    guarded(0, || {
        let (Some(state), Some(base)) = (unsafe { state_ref(state) }, unsafe { string_at(path) }) else {
            return 0;
        };
        if keys.is_null() || values.is_null() {
            return 0;
        }
        let mut changes = Vec::new();
        for index in 0.. {
            let (key, value) = unsafe { (*keys.add(index), *values.add(index)) };
            if key.is_null() {
                break;
            }
            let Some(name) = (unsafe { string_at(key) }) else { return 0 };
            if value.is_null() {
                return 0;
            }
            let value = unsafe { glib::Variant::from_glib_none(value) };
            changes.push((format!("{base}{name}"), Some(value)));
        }
        match state.apply(changes) {
            Ok(changed) => {
                state.notify(&changed, origin);
                1
            }
            Err(err) => {
                eprintln!("rsimgv: could not save the changes under {base}: {err:#}");
                0
            }
        }
    })
}

/// Removes the value of `key`, so its schema default applies again.
#[no_mangle]
pub extern "C" fn rsimgv_state_reset(state: *mut c_void, key: *const c_char, origin: *mut c_void) {
    guarded((), || {
        let (Some(state), Some(key)) = (unsafe { state_ref(state) }, unsafe { string_at(key) }) else {
            return;
        };
        match state.apply(vec![(key.clone(), None)]) {
            Ok(changed) => state.notify(&changed, origin),
            Err(err) => eprintln!("rsimgv: could not reset {key}: {err:#}"),
        }
    })
}

/// Nothing to do: every change is saved as it is made.
#[no_mangle]
pub extern "C" fn rsimgv_state_sync(_state: *mut c_void) {}

/// A settings file, and the GSettingsBackend that gives its settings to `gio::Settings`. Keep it alive for as long as
/// its settings are used: the file is watched only while it is.
pub struct YamlSettingsBackend {
    backend: gio::SettingsBackend,
    /// The state behind `backend`, kept so a whole batch of changes can be applied through `apply_batch`
    /// without going through a `gio::Settings` object per group.
    state: Arc<State>,
}

impl YamlSettingsBackend {
    /// The backend for the settings in `file`, which is created with its parent directory if that is missing. The top
    /// level of the file is at the key path `root`, which ends in `/`. Settings outside it cannot be saved. A file that
    /// does not parse does not fail here: the settings are read-only until it is fixed.
    pub fn new(file: impl Into<PathBuf>, root: &str) -> anyhow::Result<Self> {
        let file = file.into();
        if let Some(parent) = file.parent().filter(|parent| !parent.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent).with_context(|| format!("could not create {}", parent.display()))?;
        }
        let state = Arc::new(State::open(file, root.to_owned()));
        let backend = create_backend(&state);
        watch(&state);
        Ok(Self { backend, state })
    }

    /// Saves `changes` — each a full key path with its new value, or `None` to remove it — as one write, and
    /// tells GSettings about every key it changed. This is the batch behind the `write_tree` entry point,
    /// exposed so a caller holding several settings at once (settings over IPC) can commit them together:
    /// the file is loaded, merged and saved once under the cross-process lock, so either the whole batch is
    /// saved or, if loading or saving fails, none of it is.
    pub fn apply_batch(&self, changes: Vec<(String, Option<glib::Variant>)>) -> anyhow::Result<Vec<String>> {
        if changes.is_empty() {
            return Ok(Vec::new());
        }
        let changed = self.state.apply(changes)?;
        self.state.notify(&changed, std::ptr::null_mut());
        Ok(changed)
    }

    /// Settings for `schema`, saved in this backend's file. `path` overrides the schema's path, as for a relocatable
    /// schema.
    pub fn settings(&self, schema: &gio::SettingsSchema, path: Option<&str>) -> gio::Settings {
        gio::Settings::new_full(schema, Some(&self.backend), path)
    }
}
