//! The plugin manager: discovery, Python loading, contributions, events, panels and hot reload.
//!
//! Plugins are trusted extensions. The Python backend embeds CPython through PyO3 and builds widgets through
//! PyGObject; see `docs/PLUGINS.md`.

mod manifest;

#[cfg(feature = "python")]
mod bridge;
#[cfg(feature = "python")]
pub mod python;

use std::cell::RefCell;
use std::path::{Path, PathBuf};
#[cfg(feature = "python")]
use std::collections::HashMap;
#[cfg(feature = "python")]
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

use gtk::gio;
use gtk::glib;
use gtk::prelude::*;
use serde_json::{json, Value};

#[cfg(feature = "python")]
use pyo3::prelude::*;

use crate::keybindings::actions::{self, Scope};
use crate::settings::Settings;
use crate::ui::Window;
use crate::vfs;

pub use manifest::Manifest;

/// Who a plugin callback belongs to: its plugin and the generation of its code that registered it. Captured
/// where a callback is registered (signal connections, timeouts, idle calls) and installed where it runs, so
/// `host` calls work from every entry point, and a callback queued by an older generation can be dropped.
#[derive(Clone, Debug)]
pub struct PluginCtx {
    pub id: String,
    pub generation: u64,
    /// The sync action in flight for this context, if it is one (`invoke_action_sync`); lets a tokenless
    /// `rsimgv.action_done` resolve on the GTK thread.
    pub action_token: Option<u64>,
}

impl PluginCtx {
    pub fn new(id: &str, generation: u64) -> Self {
        Self { id: id.to_owned(), generation, action_token: None }
    }
}

/// Runs `f` with `ctx` as the plugin context. The single wrapper every plugin entry point goes through:
/// `activate`/`deactivate`, panel creation and destruction, action and event invocation, signal, timeout and
/// idle callbacks, and filesystem calls.
#[cfg(feature = "python")]
pub fn run_with_ctx<T>(ctx: &PluginCtx, f: impl FnOnce() -> pyo3::PyResult<T>) -> pyo3::PyResult<T> {
    python::api::run_with_ctx(ctx, f)
}

/// The icon the keybinding editor shows for plugin actions.
const PLUGIN_ICON: &str = "application-x-addon-symbolic";

struct Panel {
    window: glib::WeakRef<Window>,
    /// This panel's entry in the manager's live-panels set.
    key: PanelKey,
    panel_id: String,
    instance_id: u64,
    container: gtk::Box,
    /// The viewer's overlay, for a panel in the `viewer.overlay` slot; a sidebar panel has none.
    overlay: Option<gtk::Overlay>,
}

/// Whether the window has a place for panels in `slot`. The other slots are accepted in a manifest but not built yet.
fn builds_slot(slot: &str) -> bool {
    matches!(slot, "sidebar.bottom" | "browse.sidebar" | "viewer.overlay")
}

struct Entry {
    manifest: Manifest,
    dir: PathBuf,
    enabled: bool,
    error: Option<String>,
    #[cfg(feature = "python")]
    python: Option<python::PythonPlugin>,
    /// The filesystems the running plugin serves, by scheme.
    #[cfg(feature = "python")]
    filesystems: Vec<(String, std::sync::Arc<python::vfs::PythonProvider>)>,
    panels: Vec<Panel>,
    modified: Option<SystemTime>,
    generation: u64,
    /// Tokens of this plugin's catalogue entries, unregistered and replaced when its manifest changes.
    action_tokens: Vec<actions::PluginActionToken>,
}

#[cfg(feature = "python")]
struct Signal {
    plugin: String,
    /// A weak reference to the widget where Python allows one (so a dead widget pins nothing), else the widget.
    widget: pyo3::Py<pyo3::PyAny>,
    weak: bool,
    id: u64,
}

#[cfg(feature = "python")]
struct Source {
    plugin: String,
    id: u32,
}

/// The identity of a live panel: its plugin, its manifest panel id, and the window holding it.
type PanelKey = (String, String, usize);

fn window_key(window: &Window) -> usize {
    <gtk::Widget as gtk::glib::object::ObjectType>::as_ptr(window.upcast_ref::<gtk::Widget>()) as usize
}

struct Manager {
    app: Option<adw::Application>,
    entries: Vec<Entry>,
    next_instance: u64,
    events: Vec<(String, Value)>,
    /// Live panels, so rebuilding a window's panels (or reloading one plugin) never duplicates another's.
    live_panels: std::collections::HashSet<PanelKey>,
    #[cfg(feature = "python")]
    signals: Vec<Signal>,
    #[cfg(feature = "python")]
    sources: Vec<Source>,
}

impl Default for Manager {
    fn default() -> Self {
        Self {
            app: None,
            entries: Vec::new(),
            next_instance: 1,
            events: Vec::new(),
            live_panels: std::collections::HashSet::new(),
            #[cfg(feature = "python")]
            signals: Vec::new(),
            #[cfg(feature = "python")]
            sources: Vec::new(),
        }
    }
}

thread_local! {
    static MANAGER: RefCell<Manager> = RefCell::new(Manager::default());
}

/// One sync action an IPC call is waiting for, keyed process-wide by its token so completion works from any
/// thread (the plugin's own worker included) and nested waits cannot quit each other's loop.
#[cfg(feature = "python")]
struct Pending {
    /// `(plugin id, generation, action id)` the token was minted for.
    key: (String, u64, String),
    loop_: glib::MainLoop,
    result: std::sync::Mutex<Option<Result<Value, String>>>,
}

#[cfg(feature = "python")]
static PENDING: std::sync::LazyLock<std::sync::Mutex<HashMap<u64, std::sync::Arc<Pending>>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(HashMap::new()));

#[cfg(feature = "python")]
static NEXT_TOKEN: AtomicU64 = AtomicU64::new(1);

#[cfg(feature = "python")]
fn mint_token() -> u64 {
    NEXT_TOKEN.fetch_add(1, Ordering::Relaxed)
}

/// Which pending token a completion names. An explicit token wins; otherwise the context's in-flight token;
/// otherwise the oldest pending token for the context's `(plugin, generation)`; otherwise — a worker thread
/// with no context at all — the single pending token, or the oldest if several are in flight (the legacy
/// behaviour; concurrent completions from workers must pass their token). Pure, for testing.
#[cfg(feature = "python")]
fn resolve_pending_token(
    pending: &HashMap<u64, (String, u64, String)>,
    explicit: Option<u64>,
    ctx: Option<&PluginCtx>,
) -> Option<u64> {
    if let Some(token) = explicit {
        return pending.contains_key(&token).then_some(token);
    }
    if let Some(token) = ctx.and_then(|ctx| ctx.action_token) {
        if pending.contains_key(&token) {
            return Some(token);
        }
    }
    if let Some(ctx) = ctx {
        return pending
            .iter()
            .filter(|(_, (id, generation, _))| id == &ctx.id && *generation == ctx.generation)
            .map(|(token, _)| *token)
            .min();
    }
    pending.keys().min().copied()
}

#[cfg(feature = "python")]
fn complete_pending(token: u64, value: Result<Value, String>) {
    let pending = {
        let mut map = PENDING.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        map.remove(&token)
    };
    if let Some(pending) = pending {
        if let Ok(mut slot) = pending.result.lock() {
            if slot.is_none() {
                *slot = Some(value);
            }
        }
        pending.loop_.quit();
    }
}

/// Clones a Python object with the GIL held. Used when a stored plugin instance has to outlive a manager
/// borrow while a callback runs.
#[cfg(feature = "python")]
fn clone_py(value: &Py<PyAny>) -> Py<PyAny> {
    Python::attach(|py| value.clone_ref(py))
}

/// Queued calls from Python worker threads, with the context captured where they were queued (`None` when a
/// worker thread queued them — those run context-free, as before, and are never dropped as stale). Worker
/// threads have their own thread-locals, so this queue is a process-wide mutex rather than part of the
/// thread-local manager.
#[cfg(feature = "python")]
static IDLE: std::sync::Mutex<Vec<(Option<PluginCtx>, pyo3::Py<pyo3::PyAny>)>> = std::sync::Mutex::new(Vec::new());

/// Where plugins are looked for, in order. `RSIMGV_PLUGINS` is a colon-separated list, which is useful while
/// developing without installing. The last entries come from the `plugins.extra-directories` setting.
pub fn search_dirs(settings: &Settings) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(paths) = std::env::var_os("RSIMGV_PLUGINS") {
        dirs.extend(std::env::split_paths(&paths));
    }
    dirs.push(glib::user_data_dir().join("rsimgv").join("plugins"));
    let data_dirs = std::env::var_os("XDG_DATA_DIRS")
        .map(|dirs| std::env::split_paths(&dirs).collect::<Vec<_>>())
        .unwrap_or_else(|| vec![PathBuf::from("/usr/local/share"), PathBuf::from("/usr/share")]);
    for dir in data_dirs {
        dirs.push(dir.join("rsimgv").join("plugins"));
    }
    for dir in settings.strv("plugins.extra-directories").iter() {
        dirs.push(PathBuf::from(dir.as_str()));
    }
    dirs
}

/// Reads every manifest and registers the actions they declare. This runs before the keybinding table is first
/// used, so plugin defaults are part of it.
pub fn discover(settings: &Settings) {
    let enabled_ids: Vec<String> = settings.strv("plugins.enabled").iter().map(|id| id.to_string()).collect();
    let mut seen = std::collections::HashSet::new();
    // Filesystem schemes are unique across every plugin, not just within one manifest.
    let mut schemes = std::collections::HashSet::new();
    let mut found = Vec::new();

    for root in search_dirs(settings) {
        let candidates = plugin_dirs(&root);
        for dir in candidates {
            let manifest_path = dir.join("plugin.yaml");
            if !manifest_path.is_file() {
                continue;
            }
            let manifest = match Manifest::load(&manifest_path, &dir) {
                Ok(manifest) => manifest,
                Err(err) => {
                    eprintln!("rsimgv: plugin {}: {err}", manifest_path.display());
                    continue;
                }
            };
            if !seen.insert(manifest.id.clone()) {
                eprintln!("rsimgv: plugin {} appears more than once; using the first", manifest.id);
                continue;
            }
            if let Some(scheme) = manifest::scheme_collision(&schemes, &manifest) {
                eprintln!("rsimgv: plugin {}: filesystem scheme {scheme:?} is already provided by another plugin; skipping it", manifest.id);
                continue;
            }
            for filesystem in &manifest.contributes.filesystems {
                schemes.insert(filesystem.scheme.clone());
            }
            let mut action_tokens = Vec::new();
            for action in &manifest.contributes.actions {
                let scope = Scope::from_id(&action.scope).unwrap_or(Scope::Global);
                let name = manifest.action_name(&action.id);
                action_tokens.push(actions::register_plugin_action(
                    &name,
                    &action.label,
                    &action.description,
                    scope,
                    PLUGIN_ICON,
                    &action.default_keys,
                ));
            }
            let enabled = enabled_ids.contains(&manifest.id);
            let modified = modified_time(&dir);
            found.push(Entry {
                manifest,
                dir,
                enabled,
                error: None,
                #[cfg(feature = "python")]
                python: None,
                #[cfg(feature = "python")]
                filesystems: Vec::new(),
                panels: Vec::new(),
                modified,
                generation: 1,
                action_tokens,
            });
        }
    }

    MANAGER.with(|manager| manager.borrow_mut().entries = found);
    for index in 0..MANAGER.with(|manager| manager.borrow().entries.len()) {
        offer_filesystems(index);
    }
    vfs::set_loader(load_filesystem);
    collect_menu_items();
}

/// Tells the virtual filesystem what the plugin at `index` provides. Its schemes are known whether or not it is
/// enabled, so a location of a disabled plugin can say why it cannot be opened; only an enabled one offers to open
/// files as folders or lists places in the sidebar.
fn offer_filesystems(index: usize) {
    let (enabled, filesystems) = MANAGER.with(|manager| {
        let manager = manager.borrow();
        let entry = &manager.entries[index];
        (entry.enabled, entry.manifest.contributes.filesystems.clone())
    });
    for filesystem in filesystems {
        let scheme = filesystem.scheme;
        vfs::declare(&scheme);
        let claim = filesystem.containers.filter(|_| enabled).map(|containers| vfs::ContainerClaim {
            scheme: scheme.clone(),
            extensions: containers.extensions,
            content_types: containers.content_types,
        });
        let mounts = filesystem
            .mounts
            .into_iter()
            .filter(|_| enabled)
            .filter_map(|mount| {
                let root = vfs::Location::from_uri(&mount.root)?;
                Some(vfs::Mount { label: mount.label, root, icon: mount.icon })
            })
            .collect();
        vfs::offer(&scheme, claim, mounts);
    }
}

/// Starts the plugin that provides `scheme`, for the first location of it that is wanted.
fn load_filesystem(scheme: &str) -> Result<(), vfs::VfsError> {
    let provider = MANAGER.with(|manager| {
        manager.borrow().entries.iter().enumerate().find_map(|(index, entry)| {
            entry.manifest.contributes.filesystems.iter().any(|filesystem| filesystem.scheme == scheme).then(|| {
                #[cfg(feature = "python")]
                let running = entry.python.is_some();
                #[cfg(not(feature = "python"))]
                let running = false;
                (index, entry.manifest.name.clone(), entry.enabled, running)
            })
        })
    });
    // A scheme no plugin names is reported by whoever asked.
    let Some((index, name, enabled, running)) = provider else { return Ok(()) };
    if !enabled {
        return Err(vfs::VfsError::Unavailable(format!(
            "{scheme}: locations are provided by the plugin {name}, which is disabled"
        )));
    }
    // A plugin asking for its own scheme while it starts cannot be started again.
    thread_local! {
        static STARTING: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
    }
    if !running && !STARTING.with(|starting| starting.borrow().contains(&index)) {
        STARTING.with(|starting| starting.borrow_mut().push(index));
        load_entry(index);
        STARTING.with(|starting| starting.borrow_mut().retain(|other| *other != index));
    }
    match MANAGER.with(|manager| manager.borrow().entries[index].error.clone()) {
        Some(error) => Err(vfs::VfsError::Unavailable(format!("The plugin {name} failed: {error}"))),
        None => Ok(()),
    }
}

/// Makes the providers of the running plugin at `index` and registers them.
#[cfg(feature = "python")]
fn start_filesystems(index: usize) {
    let running = MANAGER.with(|manager| {
        let manager = manager.borrow();
        let entry = &manager.entries[index];
        let schemes: Vec<String> =
            entry.manifest.contributes.filesystems.iter().map(|filesystem| filesystem.scheme.clone()).collect();
        entry.python.as_ref().map(|plugin| {
            (clone_py(&plugin.instance), entry.manifest.id.clone(), plugin.generation, schemes)
        })
    });
    let Some((instance, id, generation, schemes)) = running else { return };
    let ctx = PluginCtx::new(&id, generation);
    for scheme in schemes {
        // The plugin is called with the manager free, since it may call back into the app.
        match python::create_filesystem(&instance, &ctx, &scheme) {
            Ok(provider) => {
                let provider = std::sync::Arc::new(provider);
                vfs::register(&scheme, provider.clone());
                MANAGER.with(|manager| manager.borrow_mut().entries[index].filesystems.push((scheme, provider)));
            }
            Err(err) => {
                eprintln!("rsimgv: plugin {id}: filesystem {scheme}: {err}");
                MANAGER.with(|manager| manager.borrow_mut().entries[index].error = Some(err));
            }
        }
    }
}

/// Takes the providers of the plugin at `index` away, so nothing more of it is called.
#[cfg(feature = "python")]
fn stop_filesystems(index: usize) {
    let filesystems = MANAGER.with(|manager| std::mem::take(&mut manager.borrow_mut().entries[index].filesystems));
    for (scheme, provider) in filesystems {
        provider.retire();
        vfs::unregister(&scheme);
    }
}

/// The plugin directories below `root`: `root` itself when it holds a manifest, and each child that does.
fn plugin_dirs(root: &Path) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if root.join("plugin.yaml").is_file() {
        dirs.push(root.to_path_buf());
        return dirs;
    }
    let Ok(entries) = std::fs::read_dir(root) else { return dirs };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() && path.join("plugin.yaml").is_file() {
            dirs.push(path);
        }
    }
    dirs.sort();
    dirs
}

/// Starts the interpreter and loads every enabled plugin. Runs on the GTK main thread during application startup.
pub fn start(app: &adw::Application, settings: &Settings) {
    MANAGER.with(|manager| {
        let mut manager = manager.borrow_mut();
        manager.app = Some(app.clone());
    });

    #[cfg(feature = "python")]
    if let Err(err) = python::init() {
        eprintln!("rsimgv: Python plugins are unavailable: {err}");
    }

    load_all();
    collect_menu_items();
    start_event_pump();
    start_watcher(settings.clone());
}

fn load_all() {
    let indices: Vec<usize> = MANAGER.with(|manager| {
        manager
            .borrow()
            .entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| entry.enabled && entry.manifest.startup == manifest::Startup::Always)
            .map(|(index, _)| index)
            .collect()
    });
    for index in indices {
        load_entry(index);
    }
}

fn load_entry(index: usize) {
    let (enabled, runtime) = MANAGER.with(|manager| {
        let manager = manager.borrow();
        let entry = &manager.entries[index];
        (entry.enabled, entry.manifest.runtime)
    });
    if !enabled {
        return;
    }

    match runtime {
        manifest::Runtime::Python => {
            #[cfg(feature = "python")]
            {
                // Clone what loading needs and drop the borrow before calling Python: activate() may call
                // back into the app (ui.timeout_add tracks its source in the manager), which needs it free.
                let (manifest, dir, generation) = MANAGER.with(|manager| {
                    let manager = manager.borrow();
                    let entry = &manager.entries[index];
                    (entry.manifest.clone(), entry.dir.clone(), entry.generation)
                });
                let loaded = python::load_plugin(&manifest, &dir, generation);
                MANAGER.with(|manager| {
                    let mut manager = manager.borrow_mut();
                    let entry = &mut manager.entries[index];
                    match loaded {
                        Ok(plugin) => {
                            entry.python = Some(plugin);
                            entry.error = None;
                        }
                        Err(err) => {
                            eprintln!("rsimgv: plugin {}: {err}", entry.manifest.id);
                            entry.python = None;
                            entry.error = Some(err);
                        }
                    }
                });
                start_filesystems(index);
            }
            #[cfg(not(feature = "python"))]
            MANAGER.with(|manager| {
                manager.borrow_mut().entries[index].error = Some("this build has no Python support".to_owned());
            });
        }
        manifest::Runtime::Native => {
            MANAGER.with(|manager| {
                manager.borrow_mut().entries[index].error = Some("native plugins are not supported by this build".to_owned());
            });
        }
    }
}

/// Builds the panels a window has a slot for. Called when a window is made and after a reload.
pub fn build_panels(window: &Window) {
    add_panels(window, None);
}

/// Builds the sidebar panels of the plugin at `only`, or of every running plugin when `only` is `None`. Panels
/// already in the window are not checked, so a caller adds only the plugins that have none yet.
fn add_panels(window: &Window, only: Option<usize>) {
    #[cfg(feature = "python")]
    {
        // A plugin with a panel is needed as soon as a window exists, even when it is on-demand.
        let lazy: Vec<usize> = MANAGER.with(|manager| {
            manager
                .borrow()
                .entries
                .iter()
                .enumerate()
                .filter(|(index, entry)| {
                    only.is_none_or(|wanted| wanted == *index)
                        && entry.enabled
                        && entry.error.is_none()
                        && entry.python.is_none()
                        && entry.manifest.contributes.panels.iter().any(|panel| builds_slot(&panel.slot))
                })
                .map(|(index, _)| index)
                .collect()
        });
        for index in lazy {
            load_entry(index);
        }

        let mut work = Vec::new();
        MANAGER.with(|manager| {
            let mut manager = manager.borrow_mut();
            // Forget panels of windows that have gone, so their keys cannot shadow a later window.
            let mut dead_keys = Vec::new();
            for entry in &mut manager.entries {
                let mut alive = Vec::new();
                for panel in std::mem::take(&mut entry.panels) {
                    if panel.window.upgrade().is_some() {
                        alive.push(panel);
                    } else {
                        dead_keys.push(panel.key.clone());
                    }
                }
                entry.panels = alive;
            }
            for key in dead_keys {
                manager.live_panels.remove(&key);
            }
            for index in 0..manager.entries.len() {
                if only.is_some_and(|wanted| wanted != index) || manager.entries[index].python.is_none() {
                    continue;
                }
                let panels: Vec<(String, String, String, String)> = manager.entries[index]
                    .manifest
                    .contributes
                    .panels
                    .iter()
                    .filter(|panel| builds_slot(&panel.slot))
                    .map(|panel| (panel.id.clone(), panel.title.clone(), panel.slot.clone(), panel.position.clone()))
                    .collect();
                for (panel_id, title, slot, position) in panels {
                    let key = (manager.entries[index].manifest.id.clone(), panel_id.clone(), window_key(window));
                    // Already live in this window (a rebuild, or another plugin's reload): never duplicate.
                    if manager.live_panels.contains(&key) {
                        continue;
                    }
                    manager.live_panels.insert(key.clone());
                    let instance_id = manager.next_instance;
                    manager.next_instance += 1;
                    let container = gtk::Box::new(gtk::Orientation::Vertical, 4);
                    container.add_css_class("rsimgv-plugin-panel");
                    if !title.is_empty() {
                        let label = gtk::Label::new(Some(&title));
                        label.set_xalign(0.0);
                        label.add_css_class("caption-heading");
                        container.append(&label);
                    }
                    let overlay = if slot == "viewer.overlay" {
                        // Over the picture, in the corner the manifest names (the top right by default). The viewer
                        // clips the overlay to the item, so the panel stays within it.
                        let overlay = window.viewer_overlay();
                        container.add_css_class("card");
                        container.add_css_class("background");
                        container.set_margin_top(12);
                        container.set_margin_bottom(12);
                        container.set_margin_start(12);
                        container.set_margin_end(12);
                        let (horizontal, vertical) = match position.as_str() {
                            "top-left" => (gtk::Align::Start, gtk::Align::Start),
                            "bottom-left" => (gtk::Align::Start, gtk::Align::End),
                            "bottom-right" => (gtk::Align::End, gtk::Align::End),
                            _ => (gtk::Align::End, gtk::Align::Start),
                        };
                        container.set_halign(horizontal);
                        container.set_valign(vertical);
                        overlay.add_overlay(&container);
                        Some(overlay)
                    } else if slot == "browse.sidebar" {
                        // The chat sidebar is open while a panel in it is shown, so it follows the panel's visibility.
                        window.browse_sidebar_host().append(&container);
                        container.connect_visible_notify({
                            let weak = window.downgrade();
                            move |_| {
                                if let Some(window) = weak.upgrade() {
                                    window.update_chat_sidebar();
                                }
                            }
                        });
                        window.update_chat_sidebar();
                        None
                    } else {
                        window.plugin_panel_host().append(&container);
                        None
                    };
                    manager.entries[index].panels.push(Panel {
                        window: window.downgrade(),
                        key,
                        panel_id: panel_id.clone(),
                        instance_id,
                        container: container.clone(),
                        overlay,
                    });
                    work.push((index, panel_id, instance_id, container));
                }
            }
        });

        for (index, panel_id, instance_id, container) in work {
            let (instance, id, generation) = MANAGER.with(|manager| {
                let manager = manager.borrow();
                let entry = &manager.entries[index];
                (
                    entry.python.as_ref().map(|plugin| clone_py(&plugin.instance)),
                    entry.manifest.id.clone(),
                    entry.python.as_ref().map_or(0, |plugin| plugin.generation),
                )
            });
            if let Some(instance) = instance {
                let context = panel_context(window);
                let ctx = PluginCtx::new(&id, generation);
                if let Err(err) = python::create_panel(&instance, &ctx, &panel_id, instance_id, &container, &context) {
                    eprintln!("rsimgv: plugin {id}: {err}");
                }
            }
        }
    }
}

/// Adds the plugin contributions to the window's main menu. The section is appended each time; callers remove
/// the previous section through the window's stored index.
pub fn build_menu(window: &Window) {
    let Some(menu) = window.plugin_menu() else { return };
    if let Some(index) = window.plugin_menu_section() {
        menu.remove(index as i32);
    }

    let section = gio::Menu::new();
    let mut added = 0;
    for (name, label) in MENU_ITEMS.with(|items| items.borrow().clone()) {
        let item = gio::MenuItem::new(Some(&label), None);
        item.set_detailed_action(&format!("win.plugin-action::{name}"));
        section.append_item(&item);
        added += 1;
    }
    if added > 0 {
        let index = menu.n_items() as u32;
        menu.append_section(None, &section);
        window.set_plugin_menu_section(Some(index));
    }
}

thread_local! {
    static MENU_ITEMS: RefCell<Vec<(String, String)>> = const { RefCell::new(Vec::new()) };
}

/// Records the menu contributions for `build_menu`, which runs per window.
fn collect_menu_items() {
    let items = MANAGER.with(|manager| {
        manager
            .borrow()
            .entries
            .iter()
            .filter(|entry| entry.enabled)
            .flat_map(|entry| {
                entry.manifest.contributes.menus.iter().filter(|menu| menu.menu == "main").map(move |menu| {
                    (entry.manifest.action_name(&menu.action), menu.label.clone())
                })
            })
            .collect::<Vec<_>>()
    });
    MENU_ITEMS.with(|stored| *stored.borrow_mut() = items);
}

/// Runs the plugin action `name` for `window`. Returns whether the action belonged to a plugin.
pub fn invoke_action(name: &str, window: &Window) -> bool {
    invoke_action_with_token(name, window, None)
}

/// As `invoke_action`, with `token` (a sync invocation's) in the context as `action_token` and installed as
/// the running context's in-flight token.
fn invoke_action_with_token(name: &str, window: &Window, token: Option<u64>) -> bool {
    #[cfg(feature = "python")]
    {
        let lazy = MANAGER.with(|manager| {
            let manager = manager.borrow();
            manager.entries.iter().position(|entry| {
                entry.enabled
                    && entry.error.is_none()
                    && entry.python.is_none()
                    && entry
                        .manifest
                        .contributes
                        .actions
                        .iter()
                        .any(|action| entry.manifest.action_name(&action.id) == name)
            })
        });
        if let Some(index) = lazy {
            load_entry(index);
        }

        let found = MANAGER.with(|manager| {
            let manager = manager.borrow();
            for entry in &manager.entries {
                if let Some(action) = entry.manifest.contributes.actions.iter().find(|action| entry.manifest.action_name(&action.id) == name) {
                    let Some(plugin) = &entry.python else {
                        let error = if entry.enabled {
                            entry.error.clone()
                        } else {
                            Some(format!("the plugin {} is disabled", entry.manifest.id))
                        };
                        return Some((None, entry.manifest.id.clone(), action.id.clone(), error));
                    };
                    return Some((
                        Some(clone_py(&plugin.instance)),
                        entry.manifest.id.clone(),
                        action.id.clone(),
                        entry.error.clone(),
                    ));
                }
            }
            None
        });
        let Some((instance, id, action, error)) = found else { return false };
        match instance {
            Some(instance) => {
                let generation = MANAGER.with(|manager| {
                    manager
                        .borrow()
                        .entries
                        .iter()
                        .find(|entry| entry.manifest.id == id)
                        .and_then(|entry| entry.python.as_ref().map(|plugin| plugin.generation))
                        .unwrap_or(0)
                });
                let mut context = action_context(window);
                if let (Some(token), Value::Object(map)) = (token, &mut context) {
                    map.insert("action_token".to_owned(), json!(token));
                }
                let mut ctx = PluginCtx::new(&id, generation);
                ctx.action_token = token;
                if let Err(err) = python::invoke_action(&instance, &ctx, &action, &context) {
                    eprintln!("rsimgv: plugin {id}: {err}");
                }
            }
            None => {
                let message = error.unwrap_or_else(|| format!("the plugin {id} is not running"));
                window.show_notification(&message, "error", 8.0);
            }
        }
        true
    }
    #[cfg(not(feature = "python"))]
    {
        let _ = (name, window, token);
        false
    }
}

/// Runs a plugin action for an IPC caller and waits for `rsimgv.action_done`. The nested main loop keeps the
/// window responsive and lets the plugin's worker thread finish and post its result. The wait is keyed by a
/// freshly minted token: completion from any thread (by token, or by the in-flight-token shim) resolves
/// exactly this wait, and a sync action invoked re-entrantly from inside this one gets its own token and loop.
#[cfg(feature = "python")]
pub fn invoke_action_sync(name: &str, window: &Window, timeout: std::time::Duration) -> Result<Value, String> {
    // Peek at the provider first, so the pending entry is keyed before the action runs (it may complete
    // synchronously inside `invoke_action_with_token`).
    let key = MANAGER.with(|manager| {
        let manager = manager.borrow();
        manager.entries.iter().find_map(|entry| {
            entry
                .manifest
                .contributes
                .actions
                .iter()
                .find(|action| entry.manifest.action_name(&action.id) == name)
                .map(|action| {
                    (
                        entry.manifest.id.clone(),
                        entry.python.as_ref().map_or(entry.generation, |plugin| plugin.generation),
                        action.id.clone(),
                    )
                })
        })
    });
    let (id, generation, action) = key.unwrap_or_else(|| (String::new(), 0, name.to_owned()));

    let token = mint_token();
    let loop_ = glib::MainLoop::new(None, false);
    let pending = std::sync::Arc::new(Pending {
        key: (id, generation, action),
        loop_: loop_.clone(),
        result: std::sync::Mutex::new(None),
    });
    PENDING.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).insert(token, pending.clone());

    let timeout_id = glib::timeout_add_local_once(timeout, move || {
        complete_pending(token, Err("the plugin did not answer in time".to_owned()));
    });

    if !invoke_action_with_token(name, window, Some(token)) {
        unsafe { glib::ffi::g_source_remove(timeout_id.as_raw()) };
        PENDING.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).remove(&token);
        return Err(format!("no plugin provides {name}"));
    }

    if pending.result.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).is_none() {
        loop_.run();
    }

    unsafe { glib::ffi::g_source_remove(timeout_id.as_raw()) };
    PENDING.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).remove(&token);
    let result = pending.result.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).take();
    match result {
        Some(Ok(Value::Object(map))) if map.contains_key("error") => {
            Err(map.get("error").and_then(Value::as_str).unwrap_or("the plugin reported an error").to_owned())
        }
        Some(Ok(value)) => Ok(value),
        Some(Err(err)) => Err(err),
        None => Err("the plugin did not report a result".to_owned()),
    }
}

/// Called by `rsimgv.action_done` without a token. Ignored unless an IPC call is waiting for a plugin action.
#[cfg(feature = "python")]
#[allow(dead_code)]
pub fn action_done(value: Value) {
    action_done_token(value, None, None);
}

/// Called by `rsimgv.action_done`. `token` is the sync invocation's token when the caller captured it
/// (worker threads must pass it); `ctx` is the calling thread's context when it has one. Resolves by token
/// first, then by the context's in-flight token, then by legacy fallback — see `resolve_pending_token`.
#[cfg(feature = "python")]
pub fn action_done_token(value: Value, token: Option<u64>, ctx: Option<PluginCtx>) {
    let resolved = {
        let map = PENDING.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let keys: HashMap<u64, (String, u64, String)> = map.iter().map(|(token, pending)| (*token, pending.key.clone())).collect();
        resolve_pending_token(&keys, token, ctx.as_ref())
    };
    if let Some(token) = resolved {
        complete_pending(token, Ok(value));
    }
}

#[cfg(not(feature = "python"))]
pub fn invoke_action_sync(_name: &str, _window: &Window, _timeout: std::time::Duration) -> Result<Value, String> {
    Err("this build has no Python support".to_owned())
}

/// Queues an event for plugins. Delivery happens on the main loop, so a plugin cannot re-enter the state change
/// that emitted it.
pub fn queue_event(name: &str, data: Value) {
    MANAGER.with(|manager| manager.borrow_mut().events.push((name.to_owned(), data)));
}

fn action_context(window: &Window) -> Value {
    let viewer = window.viewer_item().map(|item| {
        json!({
            "path": item.path.as_local_path().map(|path| path.to_string_lossy()),
            "uri": item.path.uri(),
            "width": item.width,
            "height": item.height,
        })
    });
    let folder = window.current_path();
    json!({
        "path": folder.as_ref().and_then(|folder| folder.as_local_path()).map(|path| path.to_string_lossy()),
        "uri": folder.as_ref().map(|folder| folder.uri()),
        "selected": window.selected_file(),
        "viewer": viewer,
    })
}

fn panel_context(window: &Window) -> Value {
    action_context(window)
}

/// The context a plugin sees while `host.call` runs. The active window is the same one the IPC uses.
pub fn host_call(method: &str, params: &Value) -> Result<Value, String> {
    let app = MANAGER.with(|manager| manager.borrow().app.clone()).ok_or_else(|| "rsimgv is not running".to_owned())?;
    let window = app
        .active_window()
        .and_downcast::<Window>()
        .ok_or_else(|| "no window is open".to_owned())?;
    crate::services::remote::handle(&window, method, params).map_err(|err| err.message)
}

/// The config file path of plugin `id`, which the plugin may replace with a file beside it.
pub fn config_path(id: &str) -> String {
    let dir = glib::user_config_dir().join("rsimgv").join("plugins").join(id);
    let _ = std::fs::create_dir_all(&dir);
    dir.join("config.yaml").to_string_lossy().into_owned()
}

fn config_dir(id: &str) -> PathBuf {
    glib::user_config_dir().join("rsimgv").join("plugins").join(id)
}

/// The directory plugin config lives under.
fn plugins_config_base() -> PathBuf {
    glib::user_config_dir().join("rsimgv").join("plugins")
}

/// Plugin `id`'s config directory under `base`, refusing any id that could name a path outside it.
/// A valid id is a single path component (see `manifest::valid_id`: no slashes, no `..`), and the
/// parent check keeps that true even if the id rules ever loosen.
fn config_dir_under(base: &Path, id: &str) -> Result<PathBuf, String> {
    if !manifest::valid_id(id) {
        return Err(format!("invalid plugin id {id:?}"));
    }
    let dir = base.join(id);
    if dir.parent() != Some(base) {
        return Err(format!("invalid plugin id {id:?}"));
    }
    Ok(dir)
}

/// Refuses unless `dir` (already created) canonicalises to somewhere under `base`: a symlinked plugin
/// directory must not redirect config writes outside the plugins' config tree.
fn require_under(base: &Path, dir: &Path) -> Result<(), String> {
    match (base.canonicalize(), dir.canonicalize()) {
        (Ok(base), Ok(dir)) if dir.starts_with(&base) => Ok(()),
        _ => Err(format!("plugin config directory {} escapes {}", dir.display(), base.display())),
    }
}

/// Whether discovery found a plugin with this id.
fn discovered_plugin(id: &str) -> bool {
    MANAGER.with(|manager| manager.borrow().entries.iter().any(|entry| entry.manifest.id == id))
}

fn config_json_path(id: &str) -> PathBuf {
    config_dir(id).join("config.json")
}

/// The settings a plugin exposes in the Plugins page.
pub fn plugin_settings(id: &str) -> Vec<manifest::SettingContribution> {
    MANAGER.with(|manager| {
        manager
            .borrow()
            .entries
            .iter()
            .find(|entry| entry.manifest.id == id)
            .map(|entry| entry.manifest.contributes.settings.clone())
            .unwrap_or_default()
    })
}

/// The full action name of plugin `id`'s action `action`, as the keybindings use it.
pub fn action_name(id: &str, action: &str) -> String {
    format!("plugin.{id}.{action}")
}

/// The current values of a plugin's settings: its declared defaults, overlaid with its `config.json`. A button
/// setting has no value, so it is left out.
pub fn plugin_config(id: &str) -> Value {
    // An id that could escape the config tree reads nothing at all.
    if !manifest::valid_id(id) {
        return Value::Object(serde_json::Map::new());
    }
    let mut values = serde_json::Map::new();
    for setting in plugin_settings(id) {
        if setting.kind != "button" {
            values.insert(setting.key.clone(), setting.default.clone());
        }
    }
    if let Ok(text) = std::fs::read_to_string(config_json_path(id)) {
        if let Ok(Value::Object(saved)) = serde_json::from_str::<Value>(&text) {
            for (key, value) in saved {
                values.insert(key, value);
            }
        }
    }
    Value::Object(values)
}

/// Writes one setting to the plugin's `config.json` and reloads the plugin so it reads the new value.
/// The id must be a discovered plugin's, stay inside the plugins' config tree, and name one of the
/// plugin's declared value settings: this is reachable over IPC, so an unchecked id or key would let a
/// request write JSON to an arbitrary `config.json` path.
pub fn set_plugin_setting(id: &str, key: &str, value: Value) -> Result<(), String> {
    let base = plugins_config_base();
    let directory = config_dir_under(&base, id)?;
    if !discovered_plugin(id) {
        return Err(format!("no plugin {id} is installed"));
    }
    if !plugin_settings(id).iter().any(|setting| setting.key == key && setting.kind != "button") {
        return Err(format!("plugin {id} has no setting {key}"));
    }
    let mut values = match plugin_config(id) {
        Value::Object(values) => values,
        _ => serde_json::Map::new(),
    };
    values.insert(key.to_owned(), value);
    std::fs::create_dir_all(&directory).map_err(|err| format!("cannot create {}: {err}", directory.display()))?;
    require_under(&base, &directory)?;
    let config_path = directory.join("config.json");
    let text = serde_json::to_vec_pretty(&Value::Object(values)).map_err(|err| err.to_string())?;
    crate::storage::atomic_file::write_with_mode(&config_path, &text, 0o600).map_err(|err| err.to_string())?;
    reload(Some(id))
}

/// A list of every discovered plugin, for `plugins.list`.
pub fn list() -> Value {
    MANAGER.with(|manager| {
        let manager = manager.borrow();
        let plugins: Vec<Value> = manager
            .entries
            .iter()
            .map(|entry| {
                #[cfg(feature = "python")]
                let running = entry.python.is_some();
                #[cfg(not(feature = "python"))]
                let running = false;
                json!({
                    "id": entry.manifest.id,
                    "name": entry.manifest.name,
                    "description": entry.manifest.description,
                    "version": entry.manifest.version,
                    "runtime": entry.manifest.runtime.name(),
                    "enabled": entry.enabled,
                    "running": running,
                    "error": entry.error,
                })
            })
            .collect();
        json!({"plugins": plugins})
    })
}

/// Reloads one plugin's Python code, or every plugin when `id` is `None`.
pub fn reload(id: Option<&str>) -> Result<(), String> {
    let ids: Vec<String> = MANAGER.with(|manager| {
        manager
            .borrow()
            .entries
            .iter()
            .filter(|entry| id.is_none_or(|id| id == entry.manifest.id))
            .map(|entry| entry.manifest.id.clone())
            .collect()
    });
    for id in ids {
        reload_one(&id)?;
    }
    Ok(())
}

fn reload_one(id: &str) -> Result<(), String> {
    let index = MANAGER.with(|manager| manager.borrow().entries.iter().position(|entry| entry.manifest.id == id));
    let Some(index) = index else { return Err(format!("no plugin {id}")) };

    // Read and validate the new manifest first: a broken manifest keeps the running plugin.
    let dir = MANAGER.with(|manager| manager.borrow().entries[index].dir.clone());
    let manifest = Manifest::load(&dir.join("plugin.yaml"), &dir).map_err(|err| {
        MANAGER.with(|manager| manager.borrow_mut().entries[index].error = Some(err.clone()));
        err
    })?;

    // A scheme another plugin now serves refuses the reload the same way: the running plugin stays.
    let collision = MANAGER.with(|manager| {
        let manager = manager.borrow();
        let mut taken = std::collections::HashSet::new();
        for (other, entry) in manager.entries.iter().enumerate() {
            if other != index {
                for filesystem in &entry.manifest.contributes.filesystems {
                    taken.insert(filesystem.scheme.clone());
                }
            }
        }
        manifest::scheme_collision(&taken, &manifest).map(str::to_owned)
    });
    if let Some(scheme) = collision {
        let error = format!("plugin {id}: filesystem scheme {scheme:?} is already provided by another plugin");
        MANAGER.with(|manager| manager.borrow_mut().entries[index].error = Some(error.clone()));
        return Err(error);
    }

    unload_entry(index);
    withdraw_filesystems(index);

    // Replace the catalogue entries: old tokens out, the new manifest's actions in (with canonicalised keys).
    let old_tokens = MANAGER.with(|manager| std::mem::take(&mut manager.borrow_mut().entries[index].action_tokens));
    for token in old_tokens {
        actions::unregister_plugin_action(token);
    }
    let mut new_tokens = Vec::new();
    for action in &manifest.contributes.actions {
        let scope = Scope::from_id(&action.scope).unwrap_or(Scope::Global);
        new_tokens.push(actions::register_plugin_action(
            &manifest.action_name(&action.id),
            &action.label,
            &action.description,
            scope,
            PLUGIN_ICON,
            &action.default_keys,
        ));
    }

    MANAGER.with(|manager| {
        let mut manager = manager.borrow_mut();
        manager.entries[index].manifest = manifest;
        manager.entries[index].action_tokens = new_tokens;
        manager.entries[index].modified = modified_time(&dir);
        manager.entries[index].generation = manager.entries[index].generation.saturating_add(1);
    });
    offer_filesystems(index);
    load_entry(index);
    collect_menu_items();
    resync_binding_table();

    for window in open_windows() {
        // Only this plugin's panels were removed; only its are added back, per window.
        add_panels(&window, Some(index));
        build_menu(&window);
        window.refresh_locations();
    }
    Ok(())
}

/// Rebuilds the live binding table from the current catalogue and the bindings file, after a reload changed
/// which plugin actions exist (the table is index-aligned with the catalogue).
fn resync_binding_table() {
    let text = std::fs::read_to_string(crate::keybindings::path()).ok();
    crate::keybindings::with_table(|table| {
        table.reset_all();
        if let Some(text) = &text {
            for problem in table.apply_yaml(text) {
                eprintln!("rsimgv: keybindings: {problem}");
            }
        }
    });
}

/// Turns a plugin on or off and saves the choice to `plugins.enabled`. Turning a plugin off stops its code and
/// removes its panels and menu items at once; turning it on loads it again where it needs loading.
pub fn set_enabled(id: &str, enabled: bool, settings: &Settings) -> Result<(), String> {
    let index = MANAGER.with(|manager| manager.borrow().entries.iter().position(|entry| entry.manifest.id == id));
    let Some(index) = index else { return Err(format!("no plugin {id}")) };
    let (was_enabled, needs_loading) = MANAGER.with(|manager| {
        let manager = manager.borrow();
        let entry = &manager.entries[index];
        let has_panel = entry.manifest.contributes.panels.iter().any(|panel| builds_slot(&panel.slot));
        (entry.enabled, entry.manifest.startup == manifest::Startup::Always || has_panel)
    });
    if was_enabled == enabled {
        return Ok(());
    }

    let mut enabled_ids: Vec<String> = settings.strv("plugins.enabled").iter().map(|id| id.to_string()).collect();
    enabled_ids.retain(|other| other != id);
    if enabled {
        enabled_ids.push(id.to_owned());
    }
    settings
        .set_strv("plugins.enabled", enabled_ids.as_slice())
        .map_err(|err| format!("cannot save the plugin choice: {err}"))?;

    MANAGER.with(|manager| manager.borrow_mut().entries[index].enabled = enabled);
    if enabled {
        if needs_loading {
            load_entry(index);
        }
    } else {
        unload_entry(index);
        MANAGER.with(|manager| manager.borrow_mut().entries[index].error = None);
    }
    offer_filesystems(index);
    collect_menu_items();

    for window in open_windows() {
        if enabled {
            add_panels(&window, Some(index));
        }
        build_menu(&window);
        window.refresh_locations();
    }
    Ok(())
}

/// Takes back what the manifest of the plugin at `index` offers, before it gets another.
fn withdraw_filesystems(index: usize) {
    let schemes: Vec<String> = MANAGER.with(|manager| {
        manager.borrow().entries[index].manifest.contributes.filesystems.iter().map(|f| f.scheme.clone()).collect()
    });
    for scheme in schemes {
        vfs::offer(&scheme, None, Vec::new());
    }
}

/// Stops a plugin's Python code and removes what it has put in the windows. The manifest and the actions it
/// declares stay registered, so its keybindings still resolve.
fn unload_entry(index: usize) {
    #[cfg(feature = "python")]
    {
        let (id, generation, instance, module_name, sys_path) = MANAGER.with(|manager| {
            let manager = manager.borrow();
            let entry = &manager.entries[index];
            (
                entry.manifest.id.clone(),
                entry.python.as_ref().map_or(entry.generation, |plugin| plugin.generation),
                entry.python.as_ref().map(|plugin| clone_py(&plugin.instance)),
                entry.python.as_ref().map(|plugin| plugin.module_name.clone()),
                entry.python.as_ref().and_then(|plugin| plugin.sys_path.clone()),
            )
        });
        stop_filesystems(index);
        if let Some(instance) = instance {
            let ctx = PluginCtx::new(&id, generation);
            if let Err(err) = python::deactivate(&instance, &ctx) {
                eprintln!("rsimgv: plugin {id}: {err}");
            }
        }
        remove_panels(index);
        disconnect_signals(&id);
        remove_sources(&id);
        drop_idle_for(&id, generation);
        if let Some(module_name) = module_name {
            python::purge(&module_name, &python::legacy_module_name(&id), sys_path.as_deref());
        }
        MANAGER.with(|manager| manager.borrow_mut().entries[index].python = None);
    }
    #[cfg(not(feature = "python"))]
    remove_panels(index);
}

/// The application's open windows.
fn open_windows() -> Vec<Window> {
    MANAGER.with(|manager| {
        manager
            .borrow()
            .app
            .as_ref()
            .map(|app| app.windows().into_iter().filter_map(|window| window.downcast::<Window>().ok()).collect())
            .unwrap_or_default()
    })
}

fn remove_panels(index: usize) {
    let panels = MANAGER.with(|manager| std::mem::take(&mut manager.borrow_mut().entries[index].panels));
    for panel in panels {
        MANAGER.with(|manager| {
            manager.borrow_mut().live_panels.remove(&panel.key);
        });
        #[cfg(feature = "python")]
        {
            let found = MANAGER.with(|manager| {
                let manager = manager.borrow();
                let entry = &manager.entries[index];
                entry.python.as_ref().map(|plugin| {
                    (clone_py(&plugin.instance), PluginCtx::new(&entry.manifest.id, plugin.generation))
                })
            });
            if let Some((instance, ctx)) = found {
                let _ = python::panel_destroyed(&instance, &ctx, &panel.panel_id, panel.instance_id);
            }
        }
        match &panel.overlay {
            Some(overlay) => overlay.remove_overlay(&panel.container),
            None => panel.container.unparent(),
        }
        // A chat sidebar with no panel left in it closes.
        if let Some(window) = panel.window.upgrade() {
            window.update_chat_sidebar();
        }
    }
}

fn start_event_pump() {
    glib::timeout_add_local(std::time::Duration::from_millis(50), || {
        let events = MANAGER.with(|manager| std::mem::take(&mut manager.borrow_mut().events));
        for (name, data) in events {
            dispatch_event(&name, &data);
        }
        #[cfg(feature = "python")]
        {
            let callbacks = IDLE.lock().map(|mut idle| std::mem::take(&mut *idle)).unwrap_or_default();
            for (ctx, callback) in callbacks {
                // Drop callbacks queued by a stale generation, or by a plugin now disabled or unloaded.
                if let Some(ctx) = &ctx {
                    let live = MANAGER.with(|manager| {
                        let manager = manager.borrow();
                        manager.entries.iter().any(|entry| {
                            entry.manifest.id == ctx.id
                                && entry.enabled
                                && entry.generation == ctx.generation
                                && entry.python.as_ref().is_some_and(|plugin| plugin.generation == ctx.generation)
                        })
                    });
                    if !live {
                        continue;
                    }
                }
                python::run_idle(callback, ctx.as_ref());
            }
            python::vfs::deliver_changes();
        }
        glib::ControlFlow::Continue
    });
}

fn dispatch_event(name: &str, data: &Value) {
    #[cfg(feature = "python")]
    {
        let lazy: Vec<usize> = MANAGER.with(|manager| {
            manager
                .borrow()
                .entries
                .iter()
                .enumerate()
                .filter(|(_, entry)| {
                    entry.enabled
                        && entry.error.is_none()
                        && entry.python.is_none()
                        && entry.manifest.events.iter().any(|event| event == name || event == "*")
                })
                .map(|(index, _)| index)
                .collect()
        });
        for index in lazy {
            load_entry(index);
        }

        let targets = MANAGER.with(|manager| {
            let manager = manager.borrow();
            manager
                .entries
                .iter()
                .filter(|entry| entry.enabled && entry.manifest.events.iter().any(|event| event == name || event == "*"))
                .filter_map(|entry| {
                    entry.python.as_ref().map(|plugin| {
                        (clone_py(&plugin.instance), entry.manifest.id.clone(), plugin.generation)
                    })
                })
                .collect::<Vec<_>>()
        });
        for (instance, id, generation) in targets {
            let ctx = PluginCtx::new(&id, generation);
            if let Err(err) = python::on_event(&instance, &ctx, name, data) {
                eprintln!("rsimgv: plugin {id}: {err}");
            }
        }
    }
    #[cfg(not(feature = "python"))]
    let _ = (name, data);
}

fn start_watcher(settings: Settings) {
    glib::timeout_add_seconds_local(1, move || {
        if settings.boolean("plugins.allow-reloading") && settings.boolean("plugins.auto-reload") {
            watch_once();
        }
        glib::ControlFlow::Continue
    });
}

fn watch_once() {
    let changed: Vec<String> = MANAGER.with(|manager| {
        let mut manager = manager.borrow_mut();
        let mut changed = Vec::new();
        for entry in &mut manager.entries {
            if !entry.enabled || entry.manifest.runtime != manifest::Runtime::Python {
                continue;
            }
            let modified = modified_time(&entry.dir);
            if modified.is_some() && entry.modified != modified {
                entry.modified = modified;
                changed.push(entry.manifest.id.clone());
            }
        }
        changed
    });
    for id in changed {
        if let Err(err) = reload_one(&id) {
            eprintln!("rsimgv: plugin {id}: reload failed: {err}");
        }
    }
}

fn modified_time(dir: &Path) -> Option<SystemTime> {
    fn walk(dir: &Path, newest: &mut Option<SystemTime>) {
        let Ok(entries) = std::fs::read_dir(dir) else { return };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                if path.file_name().is_some_and(|name| name == "__pycache__") {
                    continue;
                }
                walk(&path, newest);
            } else if path.extension().is_some_and(|ext| ext == "py") || path.file_name().is_some_and(|name| name == "plugin.yaml") {
                if let Ok(modified) = entry.metadata().and_then(|metadata| metadata.modified()) {
                    if newest.is_none_or(|current| modified > current) {
                        *newest = Some(modified);
                    }
                }
            }
        }
    }

    let mut newest = None;
    walk(dir, &mut newest);
    newest
}

/// Stops every plugin, called when the application shuts down: filesystems retired, panels and menus gone,
/// signals disconnected, timeouts removed, idle queues dropped — not only `deactivate`.
pub fn shutdown() {
    let indices: Vec<usize> = MANAGER.with(|manager| (0..manager.borrow().entries.len()).collect());
    for index in indices {
        unload_entry(index);
    }
    #[cfg(feature = "python")]
    {
        if let Ok(mut idle) = IDLE.lock() {
            idle.clear();
        }
        PENDING.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clear();
    }
    MANAGER.with(|manager| {
        let mut manager = manager.borrow_mut();
        manager.entries.clear();
        manager.live_panels.clear();
        #[cfg(feature = "python")]
        {
            manager.signals.clear();
            manager.sources.clear();
        }
    });
}

/// Records a GTK signal connection so a reload can disconnect it. Called from the Python `ui.connect`. The
/// widget is held by weak reference where Python allows it, so a destroyed widget pins nothing.
#[cfg(feature = "python")]
pub fn track_signal(ctx: &PluginCtx, widget: pyo3::Py<pyo3::PyAny>, id: u64) {
    let (widget, weak) = pyo3::Python::attach(|py| {
        let bound = widget.bind(py);
        match py.import("weakref").and_then(|weakref| weakref.call_method1("ref", (bound.clone(),))) {
            Ok(reference) => (reference.unbind(), true),
            Err(_) => (widget.clone_ref(py), false),
        }
    });
    MANAGER.with(|manager| {
        manager.borrow_mut().signals.push(Signal { plugin: ctx.id.clone(), widget, weak, id })
    });
}

/// Disconnects every tracked signal belonging to `plugin`, forgetting them.
#[cfg(feature = "python")]
pub fn disconnect_signals(plugin: &str) {
    let signals: Vec<Signal> = MANAGER.with(|manager| {
        let mut manager = manager.borrow_mut();
        let (ours, rest) = std::mem::take(&mut manager.signals).into_iter().partition(|signal| signal.plugin == plugin);
        manager.signals = rest;
        ours
    });
    pyo3::Python::attach(|py| {
        for signal in signals {
            let widget = signal.widget.bind(py);
            let target = if signal.weak {
                widget.call0().ok().filter(|value| !value.is_none())
            } else {
                Some(widget.clone())
            };
            if let Some(target) = target {
                let _ = target.call_method1("disconnect", (signal.id,));
            }
        }
    });
}

/// Queues a Python callable to run on the GTK main thread with `ctx` (captured where it was queued; `None`
/// from a worker thread with no context). Safe to call from a plugin's worker thread.
#[cfg(feature = "python")]
pub fn queue_idle_ctx(ctx: Option<PluginCtx>, callback: pyo3::Py<pyo3::PyAny>) {
    if let Ok(mut idle) = IDLE.lock() {
        idle.push((ctx, callback));
    }
}

/// Drops queued idle calls captured for `plugin` at `generation`.
#[cfg(feature = "python")]
fn drop_idle_for(plugin: &str, generation: u64) {
    if let Ok(mut idle) = IDLE.lock() {
        idle.retain(|(ctx, _)| ctx.as_ref().is_none_or(|ctx| ctx.id != plugin || ctx.generation != generation));
    }
}

/// Records a GLib timeout source so a reload can remove it.
#[cfg(feature = "python")]
pub fn track_source(ctx: &PluginCtx, id: u32) {
    MANAGER.with(|manager| {
        manager.borrow_mut().sources.push(Source { plugin: ctx.id.clone(), id })
    });
}

/// Forgets a timeout source id (removed by the plugin, or expired on its own), so an unload never calls
/// `g_source_remove` on a stale id.
#[cfg(feature = "python")]
pub fn untrack_source(id: u32) {
    MANAGER.with(|manager| {
        let mut manager = manager.borrow_mut();
        remove_source_id(&mut manager.sources, id);
    });
}

#[cfg(feature = "python")]
fn remove_source_id(sources: &mut Vec<Source>, id: u32) {
    sources.retain(|source| source.id != id);
}

#[cfg(feature = "python")]
fn remove_sources(plugin: &str) {
    let sources: Vec<u32> = MANAGER.with(|manager| {
        let mut manager = manager.borrow_mut();
        let (ours, rest): (Vec<_>, Vec<_>) =
            std::mem::take(&mut manager.sources).into_iter().partition(|source| source.plugin == plugin);
        manager.sources = rest;
        ours.into_iter().map(|source| source.id).collect()
    });
    for id in sources {
        unsafe { gtk::glib::ffi::g_source_remove(id) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plugin_config_directories_stay_under_the_base() {
        let base = Path::new("/cfg/rsimgv/plugins");
        assert_eq!(config_dir_under(base, "my-plugin").unwrap(), base.join("my-plugin"));
        assert_eq!(config_dir_under(base, "my.plugin").unwrap(), base.join("my.plugin"));
        for id in ["../../tmp/x", "/etc/x", "a/b", "", "..", ".hidden", "UPPER", "a..b", "-lead", "trail-"] {
            assert!(config_dir_under(base, id).is_err(), "{id}");
        }
        // An invalid id reads no config at all, and an undiscovered plugin cannot be set.
        assert_eq!(plugin_config("../../tmp/x"), Value::Object(serde_json::Map::new()));
        assert!(set_plugin_setting("../../tmp/x", "k", json!(1)).is_err());
        assert!(set_plugin_setting("never.discovered", "k", json!(1)).is_err());
    }

    #[cfg(feature = "python")]
    #[test]
    fn pending_tokens_resolve_by_token_then_context_then_oldest() {
        let mut pending: HashMap<u64, (String, u64, String)> = HashMap::new();
        pending.insert(7, ("one".to_owned(), 1, "run".to_owned()));
        pending.insert(9, ("two".to_owned(), 3, "run".to_owned()));
        pending.insert(11, ("one".to_owned(), 1, "again".to_owned()));

        // An explicit token wins outright, and an unknown one resolves nowhere.
        assert_eq!(resolve_pending_token(&pending, Some(9), None), Some(9));
        assert_eq!(resolve_pending_token(&pending, Some(4), None), None);
        // The context's in-flight token, then its oldest pending token for that generation.
        let mut ctx = PluginCtx::new("one", 1);
        assert_eq!(resolve_pending_token(&pending, None, Some(&ctx)), Some(7));
        ctx.action_token = Some(11);
        assert_eq!(resolve_pending_token(&pending, None, Some(&ctx)), Some(11));
        // No context (a worker thread): the oldest pending token, the legacy single-flight case.
        assert_eq!(resolve_pending_token(&pending, None, None), Some(7));
        assert_eq!(resolve_pending_token(&HashMap::new(), None, None), None);
        // A stale generation matches nothing of its own.
        let stale = PluginCtx::new("one", 2);
        assert_eq!(resolve_pending_token(&pending, None, Some(&stale)), None);
    }

    #[cfg(feature = "python")]
    #[test]
    fn expired_sources_are_forgotten_by_id() {
        let mut sources = vec![
            Source { plugin: "p".to_owned(), id: 10 },
            Source { plugin: "p".to_owned(), id: 11 },
            Source { plugin: "q".to_owned(), id: 12 },
        ];
        remove_source_id(&mut sources, 10);
        remove_source_id(&mut sources, 99);
        assert_eq!(sources.iter().map(|source| source.id).collect::<Vec<_>>(), [11, 12]);
    }
}

/// Asks for the plugin `id` to be reloaded after the current callback returns.
pub fn request_reload(id: &str) {
    let id = id.to_owned();
    glib::idle_add_local_once(move || {
        if let Err(err) = reload(Some(&id)) {
            eprintln!("rsimgv: plugin {id}: reload failed: {err}");
        }
    });
}
