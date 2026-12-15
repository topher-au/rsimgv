//! GSettings for the application, stored as YAML in `~/.config/rsimgv/rsimgv.conf` (or `RSIMGV_CONFIG`).
//!
//! The backend is an object the application creates and gives to `gio::Settings` itself, so nothing is selected by the
//! environment or registered with GIO. `storage` is the file format and `backend` the GSettingsBackend behind it, whose
//! C subclass is native/backend.c.
//!
//! The file nests each setting by its key path below the schema's path, to any depth: a setting at
//! `/au/topher/rsimgv/window/sidebar/width` is saved as `width` under `window` and `sidebar`. Each group is a child schema
//! in `data/au.topher.rsimgv.gschema.xml`, and code names a setting by its dotted path, `window.sidebar.width`, through
//! `tree::Settings`.

mod backend;
#[cfg(test)]
mod tests;
mod storage;
mod tree;

use std::cell::RefCell;
use std::path::PathBuf;

use anyhow::Context;
use gtk::{gio, glib};

pub use backend::YamlSettingsBackend;
pub use tree::{ChangedHandler, GuardHandle, Settings};

/// The schema of the application's settings.
pub const SCHEMA_ID: &str = "au.topher.rsimgv";

/// Where the settings file is: `RSIMGV_CONFIG` if set, otherwise `~/.config/rsimgv/rsimgv.conf`.
pub fn config_path() -> PathBuf {
    std::env::var_os("RSIMGV_CONFIG")
        .map(PathBuf::from)
        .unwrap_or_else(|| glib::user_config_dir().join("rsimgv").join("rsimgv.conf"))
}

/// The application's backend and schema, kept for `app_settings`. Only the main thread uses settings.
struct App {
    backend: YamlSettingsBackend,
    schema: gio::SettingsSchema,
    /// The top-level key path of the schema, kept to turn dotted setting names into the full key paths the
    /// backend saves by.
    root: String,
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

/// Opens the application's settings in `config_path()`, and returns them. Call this once, before any other settings
/// are read; `app_settings` gives more objects for the same file.
pub fn open() -> anyhow::Result<Settings> {
    let schema = gio::SettingsSchemaSource::default()
        .and_then(|source| source.lookup(SCHEMA_ID, true))
        .with_context(|| format!("the settings schema {SCHEMA_ID} is not installed"))?;
    let root = schema.path().with_context(|| format!("the settings schema {SCHEMA_ID} has no path"))?;
    let backend = YamlSettingsBackend::new(config_path(), &root)?;
    let settings = Settings::new(backend.settings(&schema, None));
    check_schemas(&settings, &root)?;
    APP.with(|app| *app.borrow_mut() = Some(App { backend, schema, root: root.to_string() }));
    Ok(settings)
}

/// The schema this source ships, embedded so the installed one can be checked against it.
const SHIPPED_SCHEMA: &str = include_str!("../../data/au.topher.rsimgv.gschema.xml");

/// Checks that `settings` has every group and every key the application's settings ship with. An installed schema
/// older than the binary lacks the groups and keys added since, and the first setting read from one would panic;
/// failing here instead says what is wrong and how to fix it. A key is checked in its own group, through the
/// installed schema (`Settings::has`, over `gio::SettingsSchema`'s keys), as a group alone would not notice a
/// key added to a group the older schema already had.
fn check_schemas(settings: &Settings, root: &str) -> anyhow::Result<()> {
    let mut group = String::new();
    let mut id = SCHEMA_ID;
    for line in SHIPPED_SCHEMA.lines() {
        let trimmed = line.trim();
        if let Some(tag) = trimmed.strip_prefix("<schema ") {
            let (Some(schema_id), Some(path)) = (attribute(tag, "id=\""), attribute(tag, "path=\"")) else { continue };
            id = schema_id;
            group = path.strip_prefix(root).and_then(|below| below.strip_suffix('/')).map(|below| below.replace('/', ".")).unwrap_or_default();
            anyhow::ensure!(
                settings.has_group(&group),
                "the installed settings schema {id} is older than this build: it has no {group} group; reinstall rsimgv"
            );
        } else if let Some(tag) = trimmed.strip_prefix("<key ") {
            let Some(key) = attribute(tag, "name=\"") else { continue };
            let dotted = if group.is_empty() { key.to_owned() } else { format!("{group}.{key}") };
            anyhow::ensure!(
                settings.has(&dotted),
                "the installed settings schema {id} is older than this build: it has no {dotted} key; reinstall rsimgv"
            );
        }
    }
    Ok(())
}

/// The value of the attribute `name`, such as `id="`, in the rest of a `<schema` tag.
fn attribute<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    tag.split_once(name)?.1.split_once('"').map(|(value, _)| value)
}

/// New `Settings` for the application's schema, on the backend `open` created.
///
/// Panics if `open` has not been called on this thread.
pub fn app_settings() -> Settings {
    APP.with(|app| {
        let app = app.borrow();
        let app = app.as_ref().expect("settings::open runs before any settings are used");
        Settings::new(app.backend.settings(&app.schema, None))
    })
}

/// Saves `changes` — each a dotted setting name with its new value, or `None` to reset it — as one write to
/// the application's settings file, and returns the full key paths whose value changed.
///
/// The caller validates every key and value first; the backend then loads, merges and saves the file once, so
/// a failure to load or save leaves every setting in the batch unsaved rather than some of them saved.
///
/// Panics if `open` has not been called on this thread.
pub fn apply_settings_batch(changes: Vec<(String, Option<glib::Variant>)>) -> anyhow::Result<Vec<String>> {
    APP.with(|app| {
        let app = app.borrow();
        let app = app.as_ref().expect("settings::open runs before any settings are used");
        // A dotted name is its group path and key joined by `.`, and the group path is the key path below the
        // schema's root with `/` for `.` (see `tree`'s naming), so the full path is the root plus the name
        // with every `.` as `/`. A key part itself never holds a `.`.
        let changes = changes
            .into_iter()
            .map(|(key, value)| (format!("{}{}", app.root, key.replace('.', "/")), value))
            .collect();
        app.backend.apply_batch(changes)
    })
}
