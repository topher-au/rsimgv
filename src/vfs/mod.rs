//! The virtual filesystem: every file the app shows is named by a `Location` and reached through the `Provider` of its
//! scheme. The local filesystem is one provider among them, and plugins add others.
//!
//! The async functions are for the main thread: they find the provider there, which may load a plugin, and do the work
//! on a worker thread. The functions in `blocking` are for code already on a worker thread.

mod cache;
mod favourites;
mod gvfs;
mod gio_info;
mod local;
mod location;
mod provider;

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, LazyLock, RwLock};

use gtk::gio;

pub use favourites::{target as favourite_target, FavouritesProvider, FAVOURITES_SCHEME};
pub use gvfs::mount;
pub use local::LocalProvider;
pub use location::{Location, LOCAL_SCHEME};
pub use provider::{
    Cancel, Capabilities, Change, ChangeSink, Child, EditableProperty, Enrichment, FileKind, Metadata, PropertyGroup, PropertyKind,
    Provider, ReadSeek, Usage, VfsError, WatchGuard,
};

/// A file type that a scheme opens as though it were a folder.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ContainerClaim {
    pub scheme: String,
    /// File name extensions, in lower case and without the dot.
    pub extensions: Vec<String>,
    pub content_types: Vec<String>,
}

/// A place to start browsing a scheme from, listed in the sidebar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mount {
    pub label: String,
    pub root: Location,
    /// A themed icon's name.
    pub icon: Option<String>,
}

#[derive(Default)]
struct Registry {
    providers: HashMap<String, Arc<dyn Provider>>,
    claims: Vec<ContainerClaim>,
    mounts: Vec<Mount>,
    /// Schemes whose providers may not be made yet.
    declared: HashSet<String>,
}

static REGISTRY: LazyLock<RwLock<Registry>> = LazyLock::new(|| {
    let mut registry = Registry::default();
    registry.providers.insert(LOCAL_SCHEME.to_owned(), Arc::new(LocalProvider));
    registry.providers.insert(FAVOURITES_SCHEME.to_owned(), Arc::new(FavouritesProvider));
    registry.mounts.push(favourites::mount());
    let gvfs: Arc<dyn Provider> = Arc::new(gvfs::GioProvider);
    for scheme in gvfs::schemes() {
        registry.providers.insert(scheme, gvfs.clone());
    }
    RwLock::new(registry)
});

/// Makes the provider of a scheme available, for a scheme whose provider is made when first wanted.
type Loader = Rc<dyn Fn(&str) -> Result<(), VfsError>>;

thread_local! {
    static LOADER: RefCell<Option<Loader>> = const { RefCell::new(None) };
}

fn read_registry() -> std::sync::RwLockReadGuard<'static, Registry> {
    REGISTRY.read().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn write_registry() -> std::sync::RwLockWriteGuard<'static, Registry> {
    REGISTRY.write().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Serves `scheme` with `provider` from now on.
#[cfg_attr(not(feature = "python"), allow(dead_code))] // Only plugins add providers.
pub fn register(scheme: &str, provider: Arc<dyn Provider>) {
    write_registry().providers.insert(scheme.to_owned(), provider);
}

/// Takes away the provider of `scheme`. Its container claims and mounts stay.
#[cfg_attr(not(feature = "python"), allow(dead_code))] // Only plugins add providers.
pub fn unregister(scheme: &str) {
    write_registry().providers.remove(scheme);
}

/// Sets what the sidebar and the file lists offer of `scheme`, in place of what it offered before.
pub fn offer(scheme: &str, claim: Option<ContainerClaim>, mounts: Vec<Mount>) {
    let mut registry = write_registry();
    registry.claims.retain(|claim| claim.scheme != scheme);
    registry.mounts.retain(|mount| mount.root.scheme() != scheme);
    registry.claims.extend(claim);
    registry.mounts.extend(mounts);
}

/// The places offered for browsing, in the order they were registered.
pub fn mounts() -> Vec<Mount> {
    read_registry().mounts.clone()
}

/// The schemes that are the app's own or the system's, which a plugin cannot provide.
pub fn built_in_schemes() -> Vec<String> {
    let mut schemes = gvfs::schemes();
    schemes.extend(["file", "http", "https", "resource", FAVOURITES_SCHEME].map(String::from));
    schemes
}

/// Notes that something provides `scheme`, whose provider is made when first wanted.
pub fn declare(scheme: &str) {
    write_registry().declared.insert(scheme.to_owned());
}

/// Whether locations of `scheme` are something the app can open, or could with a plugin it has.
pub fn knows(scheme: &str) -> bool {
    let registry = read_registry();
    registry.providers.contains_key(scheme) || registry.declared.contains(scheme)
}

/// Sets how a scheme with no provider yet gets one. Called from the main thread.
pub fn set_loader(loader: impl Fn(&str) -> Result<(), VfsError> + 'static) {
    LOADER.with(|slot| *slot.borrow_mut() = Some(Rc::new(loader)));
}

/// The location of a file as GIO names it, such as one a dialog or a drop gives. A place the app can open under its
/// URI keeps it, and anything else is taken at the local path GIO has for it, if it has one.
pub fn from_gio(file: &gio::File) -> Option<Location> {
    use gio::prelude::FileExt;

    let named = Location::from_uri(&file.uri()).filter(|location| location.is_local() || knows(location.scheme()));
    named.or_else(|| file.path().map(Location::local))
}

/// `location` as a file other applications can be given, if they have a way to reach it.
pub fn to_gio(location: &Location) -> Option<gio::File> {
    use gio::prelude::VfsExt;

    if let Some(path) = location.as_local_path() {
        return Some(gio::File::for_path(path));
    }
    if let Some(path) = registered(location).and_then(|provider| provider.local_path(location)) {
        return Some(gio::File::for_path(path));
    }
    let gio_reads_it = gio::Vfs::default().supported_uri_schemes().iter().any(|scheme| scheme == location.scheme());
    (gio_reads_it && !read_registry().declared.contains(location.scheme())).then(|| gio::File::for_uri(location.uri()))
}

/// The inside of the file at `location`, if a provider opens files of its kind as folders.
pub fn container_for(location: &Location, content_type: Option<&str>) -> Option<Location> {
    let extension = location.extension();
    let registry = read_registry();
    let claim = registry.claims.iter().find(|claim| {
        extension.as_ref().is_some_and(|extension| claim.extensions.contains(extension))
            || content_type.is_some_and(|kind| claim.content_types.iter().any(|claimed| claimed == kind))
    })?;
    Some(Location::container(&claim.scheme, location))
}

fn registered(location: &Location) -> Option<Arc<dyn Provider>> {
    read_registry().providers.get(location.scheme()).cloned()
}

fn unavailable(location: &Location) -> VfsError {
    VfsError::Unavailable(format!("Nothing can open {}: locations", location.scheme()))
}

/// The provider of `location`'s scheme, made now if need be. For the main thread.
pub fn provider_for(location: &Location) -> Result<Arc<dyn Provider>, VfsError> {
    // A file inside a container is read through the container, which may be another scheme's.
    if let Some((outer, _)) = location.split_container() {
        provider_for(&outer)?;
    }
    if let Some(provider) = registered(location) {
        return Ok(provider);
    }
    if let Some(loader) = LOADER.with(|slot| slot.borrow().clone()) {
        loader(location.scheme())?;
    }
    registered(location).ok_or_else(|| unavailable(location))
}

/// What the provider of `location` can do, or nothing if it has none.
pub fn capabilities(location: &Location) -> Capabilities {
    registered(location).map(|provider| provider.capabilities()).unwrap_or_default()
}

/// Runs `work` with the provider of `location` on a worker thread.
pub async fn run<T: Send + 'static>(
    location: &Location,
    work: impl FnOnce(&dyn Provider, &Location) -> Result<T, VfsError> + Send + 'static,
) -> Result<T, VfsError> {
    let provider = provider_for(location)?;
    let location = location.clone();
    gio::spawn_blocking(move || work(provider.as_ref(), &location))
        .await
        .unwrap_or_else(|_| Err(VfsError::Other("The filesystem provider failed".to_owned())))
}

pub async fn stat(location: &Location) -> Result<Metadata, VfsError> {
    run(location, |provider, location| provider.stat(location)).await
}

pub async fn delete(location: &Location) -> Result<(), VfsError> {
    run(location, |provider, location| provider.delete(location)).await
}

/// Every provider there is, by scheme, made now if need be: those a plugin declared are loaded, so a lookup
/// finds the Stash provider even before `stash:///` itself was visited. For the main thread.
fn all_providers() -> Vec<(String, Arc<dyn Provider>)> {
    let declared: Vec<String> = read_registry().declared.iter().cloned().collect();
    for scheme in declared {
        if let Some(dummy) = Location::from_uri(&format!("{scheme}:///")) {
            let _ = provider_for(&dummy);
        }
    }
    read_registry().providers.iter().map(|(scheme, provider)| (scheme.clone(), provider.clone())).collect()
}

/// Whether any provider can change the tags of the file at `location`: its own, or another that looks files
/// up wherever they are, such as Stash matching a local file by its hash. For the main thread.
pub fn tags_editable(location: &Location) -> bool {
    capabilities(location).edit_tags || !editors(Editable::Tags).is_empty()
}

/// Whether any provider can change the performers of the file at `location`, as `tags_editable` is for tags.
pub fn performers_editable(location: &Location) -> bool {
    capabilities(location).edit_performers || !editors(Editable::Performers).is_empty()
}

/// Whether any provider can change the editable properties of the file at `location`, as `tags_editable` is for tags.
pub fn properties_editable(location: &Location) -> bool {
    capabilities(location).edit_properties || !editors(Editable::Properties).is_empty()
}

/// Whether any provider holds a still picture for the file at `location` that can be replaced, as
/// `tags_editable` is for tags. For the main thread.
pub fn cover_editable(location: &Location) -> bool {
    capabilities(location).remote_cover || !editors(Editable::Cover).is_empty()
}

/// How long what another system was fetched as saying of a file is kept and shown without asking again:
/// a week. What is changed through rsimgv itself, such as a title edited here, updates what is kept at
/// once, and asking for one file on its own, as `enrich` does, always asks afresh. That a file was not
/// found there is kept for a day only, since the server may merely have been unreachable when asked.
const REMOTE_INFO_TTL_SECONDS: i64 = 7 * 24 * 3600;
const REMOTE_MISS_TTL_SECONDS: i64 = 24 * 3600;

/// Keeps what another system now says of the file at `location`, for showing in later runs without asking
/// again. Where it has none that is this file, that is kept instead, until it goes stale.
fn store_remote(location: &Location, enriched: Option<&Enrichment>) {
    if let Some(store) = crate::storage::remote_info::RemoteInfo::shared() {
        match enriched {
            Some(enriched) => store.put(
                location,
                true,
                enriched.title.as_deref(),
                &enriched.tags,
                &enriched.performers,
                enriched.rating,
            ),
            None => store.put(location, false, None, &[], &[], None),
        }
    }
}

/// What another system knows of the file at `location`, looked up through every provider: the file's own
/// first, then any that look files up wherever they are. `None` if none knows it. What was found is kept
/// locally, as `enrich_many` keeps it.
pub async fn enrich(location: &Location) -> Option<Enrichment> {
    let mut providers = all_providers();
    providers.sort_by_key(|(scheme, _)| scheme != location.scheme());
    let providers: Vec<Arc<dyn Provider>> = providers.into_iter().map(|(_, provider)| provider).collect();
    let location = location.clone();
    let found = gio::spawn_blocking(move || {
        for provider in &providers {
            if let Ok(Some(enriched)) = provider.enrich(&location) {
                store_remote(&location, Some(&enriched));
                return Some(enriched);
            }
        }
        store_remote(&location, None);
        None
    })
    .await
    .ok()
    .flatten();
    found
}

/// What another system knows of each of `locations`, one entry per location in the same order: what is
/// already kept locally and not yet stale is taken from there, and the rest are asked for together,
/// through every provider that can say, so a folder of files another system has is one round of requests
/// rather than one per file. What is found, and what is not, is kept locally either way.
pub async fn enrich_many(locations: &[Location]) -> Vec<Option<Enrichment>> {
    if locations.is_empty() {
        return Vec::new();
    }
    let providers: Vec<Arc<dyn Provider>> =
        all_providers().into_iter().map(|(_, provider)| provider).filter(|provider| provider.has_enrich()).collect();
    let locations = locations.to_vec();
    let count = locations.len();
    gio::spawn_blocking(move || {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |when| when.as_secs() as i64);
        let mut results: Vec<Option<Enrichment>> = vec![None; count];
        let mut missing: Vec<usize> = Vec::new();
        let kept = crate::storage::remote_info::RemoteInfo::shared().map(|store| store.get_many(&locations));
        for (index, location) in locations.iter().enumerate() {
            match kept.as_ref().and_then(|kept| kept.get(location)).filter(|remote| {
                let ttl = if remote.found { REMOTE_INFO_TTL_SECONDS } else { REMOTE_MISS_TTL_SECONDS };
                now - remote.fetched_at < ttl
            }) {
                Some(remote) if remote.found => {
                    results[index] = Some(Enrichment {
                        tags: remote.tags.clone(),
                        performers: remote.performers.clone(),
                        rating: remote.rating,
                        views: 0,
                        watched_seconds: 0.0,
                        title: remote.title.clone(),
                    });
                }
                Some(_) => {}
                None => missing.push(index),
            }
        }
        for provider in &providers {
            if missing.is_empty() {
                break;
            }
            let wanted: Vec<Location> = missing.iter().map(|&index| locations[index].clone()).collect();
            if let Ok(batch) = provider.enrich_many(&wanted) {
                let mut still_missing = Vec::new();
                for (slot, enriched) in missing.iter().zip(batch) {
                    match enriched {
                        Some(enriched) => {
                            store_remote(&locations[*slot], Some(&enriched));
                            results[*slot] = Some(enriched);
                        }
                        None => still_missing.push(*slot),
                    }
                }
                missing = still_missing;
            }
        }
        for index in missing {
            store_remote(&locations[index], None);
        }
        results
    })
    .await
    .unwrap_or_else(|_| vec![None; count])
}

/// What a file can be given through a provider that looks it up wherever it is, as `enrich` does.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Editable {
    Tags,
    Performers,
    Properties,
    Cover,
}

/// The providers that can change the `kind` of a file at any location, by looking it up as `enrich` does.
fn editors(kind: Editable) -> Vec<Arc<dyn Provider>> {
    all_providers()
        .into_iter()
        .map(|(_, provider)| provider)
        .filter(|provider| {
            let capabilities = provider.capabilities();
            let capable = match kind {
                Editable::Tags => capabilities.edit_tags,
                Editable::Performers => capabilities.edit_performers,
                Editable::Properties => capabilities.edit_properties,
                Editable::Cover => capabilities.remote_cover,
            };
            capable && provider.has_enrich()
        })
        .collect()
}

/// Every tag the file at `location` could be given, as its filesystem offers them. A filesystem that cannot
/// change tags of its own files is passed over for one that looks the file up wherever it is.
pub async fn available_tags(location: &Location) -> Result<Vec<String>, VfsError> {
    if capabilities(location).edit_tags {
        return run(location, |provider, location| provider.available_tags(location)).await;
    }
    let editors = editors(Editable::Tags);
    let location = location.clone();
    gio::spawn_blocking(move || {
        for provider in &editors {
            if let Ok(tags) = provider.available_tags(&location) {
                return Ok(tags);
            }
        }
        Err(VfsError::Unsupported)
    })
    .await
    .unwrap_or_else(|_| Err(VfsError::Other("The filesystem provider failed".to_owned())))
}

/// Every performer the file at `location` could be given, as `available_tags` is for tags.
pub async fn available_performers(location: &Location) -> Result<Vec<String>, VfsError> {
    if capabilities(location).edit_performers {
        return run(location, |provider, location| provider.available_performers(location)).await;
    }
    let editors = editors(Editable::Performers);
    let location = location.clone();
    gio::spawn_blocking(move || {
        for provider in &editors {
            if let Ok(performers) = provider.available_performers(&location) {
                return Ok(performers);
            }
        }
        Err(VfsError::Unsupported)
    })
    .await
    .unwrap_or_else(|_| Err(VfsError::Other("The filesystem provider failed".to_owned())))
}

/// Gives the file at `location` exactly `tags`, through its own filesystem if it can change tags, and
/// otherwise through one that looks the file up wherever it is.
pub async fn set_tags(location: &Location, tags: &[String]) -> Result<(), VfsError> {
    if capabilities(location).edit_tags {
        let tags = tags.to_vec();
        return run(location, move |provider, location| provider.set_tags(location, &tags)).await;
    }
    let editors = editors(Editable::Tags);
    let (location, tags) = (location.clone(), tags.to_vec());
    gio::spawn_blocking(move || {
        for provider in &editors {
            if let Ok(()) = provider.set_tags(&location, &tags) {
                return Ok(());
            }
        }
        Err(VfsError::Unsupported)
    })
    .await
    .unwrap_or_else(|_| Err(VfsError::Other("The filesystem provider failed".to_owned())))
}

/// Gives the file at `location` exactly `performers`, as `set_tags` is for tags.
pub async fn set_performers(location: &Location, performers: &[String]) -> Result<(), VfsError> {
    if capabilities(location).edit_performers {
        let performers = performers.to_vec();
        return run(location, move |provider, location| provider.set_performers(location, &performers)).await;
    }
    let editors = editors(Editable::Performers);
    let (location, performers) = (location.clone(), performers.to_vec());
    gio::spawn_blocking(move || {
        for provider in &editors {
            if let Ok(()) = provider.set_performers(&location, &performers) {
                return Ok(());
            }
        }
        Err(VfsError::Unsupported)
    })
    .await
    .unwrap_or_else(|_| Err(VfsError::Other("The filesystem provider failed".to_owned())))
}

/// The editable properties of the file at `location`, as its filesystem offers them for changing. A filesystem
/// that cannot change properties of its own files is passed over for one that looks the file up wherever it is.
pub async fn editable_properties(location: &Location) -> Result<Vec<EditableProperty>, VfsError> {
    if capabilities(location).edit_properties {
        return run(location, |provider, location| provider.editable_properties(location)).await;
    }
    let editors = editors(Editable::Properties);
    let location = location.clone();
    gio::spawn_blocking(move || {
        for provider in &editors {
            if let Ok(properties) = provider.editable_properties(&location) {
                return Ok(properties);
            }
        }
        Err(VfsError::Unsupported)
    })
    .await
    .unwrap_or_else(|_| Err(VfsError::Other("The filesystem provider failed".to_owned())))
}

/// Gives the file at `location` the given properties, as `set_tags` is for tags.
pub async fn set_properties(location: &Location, properties: &[(String, String)]) -> Result<(), VfsError> {
    if capabilities(location).edit_properties {
        let properties = properties.to_vec();
        return run(location, move |provider, location| provider.set_properties(location, &properties)).await;
    }
    let editors = editors(Editable::Properties);
    let (location, properties) = (location.clone(), properties.to_vec());
    gio::spawn_blocking(move || {
        for provider in &editors {
            if let Ok(()) = provider.set_properties(&location, &properties) {
                return Ok(());
            }
        }
        Err(VfsError::Unsupported)
    })
    .await
    .unwrap_or_else(|_| Err(VfsError::Other("The filesystem provider failed".to_owned())))
}

thread_local! {
    /// The titles another system is known to give each file, for the main thread: `Some(None)` where it was
    /// asked and it has none, where an absent entry means it has not been asked yet.
    static REMOTE_TITLES: RefCell<HashMap<Location, Option<String>>> = RefCell::new(HashMap::new());
    /// What is still waiting to be told of a file's remote title, while it is being looked up.
    static REMOTE_TITLE_WAITING: RefCell<HashMap<Location, Vec<Rc<dyn Fn(Option<String>)>>>> = RefCell::new(HashMap::new());
    /// The files whose remote titles are being gathered to ask for together, and whether a gathering is
    /// already waiting to be asked for.
    static REMOTE_TITLE_PENDING: RefCell<Vec<Location>> = RefCell::new(Vec::new());
    static TITLE_FLUSH_SCHEDULED: Cell<bool> = const { Cell::new(false) };
}

/// How long title lookups are gathered for before they are asked for together: long enough for the items
/// of a folder being laid out to gather, short enough that none waits noticeably on the others.
const TITLE_GATHER: std::time::Duration = std::time::Duration::from_millis(75);

/// The title another system is known to give the file at `location`, where one was looked up: `Some(None)`
/// where it was asked and there is none, and `None` where it has not been asked yet. For the main thread.
pub fn cached_remote_title(location: &Location) -> Option<Option<String>> {
    REMOTE_TITLES.with(|titles| titles.borrow().get(location).cloned())
}

/// Notes the title another system gives the file at `location`, telling whatever was waiting for it. For the main thread.
pub fn set_cached_remote_title(location: &Location, title: Option<String>) {
    REMOTE_TITLES.with(|titles| {
        let mut titles = titles.borrow_mut();
        if titles.len() >= 50_000 {
            titles.clear();
        }
        titles.insert(location.clone(), title.clone());
    });
    let waiting = REMOTE_TITLE_WAITING.with(|waiting| waiting.borrow_mut().remove(location).unwrap_or_default());
    for ready in waiting {
        ready(title.clone());
    }
}

/// Looks up the title another system gives the file at `location`, calling `ready` with it on the main loop:
/// at once where it is already known, and otherwise once it has been looked up through `enrich_many` —
/// gathered with the lookups asked for shortly before and after it, so a folder of files is asked for
/// together rather than one by one, and asked for only once per file however many ask. For the main thread.
pub fn request_remote_title(location: &Location, ready: impl Fn(Option<String>) + 'static) {
    if let Some(title) = cached_remote_title(location) {
        ready(title);
        return;
    }
    let ready: Rc<dyn Fn(Option<String>)> = Rc::new(ready);
    let looking = REMOTE_TITLE_WAITING.with(|waiting| {
        let mut waiting = waiting.borrow_mut();
        if waiting.contains_key(location) {
            waiting.get_mut(location).expect("just checked").push(ready);
            false
        } else {
            waiting.insert(location.clone(), vec![ready]);
            true
        }
    });
    if !looking {
        return;
    }
    REMOTE_TITLE_PENDING.with(|pending| pending.borrow_mut().push(location.clone()));
    if !TITLE_FLUSH_SCHEDULED.with(|scheduled| scheduled.replace(true)) {
        glib::timeout_add_local_once(TITLE_GATHER, flush_pending_remote_titles);
    }
}

/// Asks for the gathered remote titles together, through `enrich_many`, and tells whatever was waiting
/// for each of them. For the main thread.
fn flush_pending_remote_titles() {
    TITLE_FLUSH_SCHEDULED.with(|scheduled| scheduled.set(false));
    let pending = REMOTE_TITLE_PENDING.with(|pending| std::mem::take(&mut *pending.borrow_mut()));
    if pending.is_empty() {
        return;
    }
    glib::spawn_future_local(async move {
        let results = enrich_many(&pending).await;
        for (location, enriched) in pending.into_iter().zip(results) {
            let title = enriched
                .and_then(|enriched| enriched.title)
                .map(|title| title.trim().to_owned())
                .filter(|title| !title.is_empty());
            set_cached_remote_title(&location, title);
        }
    });
}

/// Replaces the still picture another system holds for the file at `location` with `image`, through its own
/// filesystem if it can, and otherwise through one that holds such a picture wherever it finds the file.
pub async fn set_remote_cover(location: &Location, image: &[u8]) -> Result<(), VfsError> {
    if capabilities(location).remote_cover {
        let image = image.to_vec();
        return run(location, move |provider, location| provider.set_remote_cover(location, &image)).await;
    }
    let providers: Vec<Arc<dyn Provider>> = all_providers()
        .into_iter()
        .map(|(_, provider)| provider)
        .filter(|provider| provider.capabilities().remote_cover && provider.has_enrich())
        .collect();
    let (location, image) = (location.clone(), image.to_vec());
    gio::spawn_blocking(move || {
        for provider in &providers {
            if let Ok(()) = provider.set_remote_cover(&location, &image) {
                return Ok(());
            }
        }
        Err(VfsError::Unsupported)
    })
    .await
    .unwrap_or_else(|_| Err(VfsError::Other("The filesystem provider failed".to_owned())))
}

/// A path at which other programs can read the file at `location`: its own, or a copy's.
pub async fn local_copy(location: &Location, cancel: &Cancel) -> Result<PathBuf, VfsError> {
    // A file that has a path needs no worker thread to say so.
    if let Some(path) = location.as_local_path() {
        return Ok(path.to_path_buf());
    }
    let cancel = cancel.clone();
    run(location, move |provider, location| blocking::local_copy_with(provider, location, &cancel)).await
}

/// The same operations for code already on a worker thread. They find only providers that are registered: whatever made
/// a location known on the main thread has loaded its provider.
pub mod blocking {
    use super::*;

    pub fn provider_for(location: &Location) -> Result<Arc<dyn Provider>, VfsError> {
        registered(location).ok_or_else(|| unavailable(location))
    }

    pub fn stat(location: &Location) -> Result<Metadata, VfsError> {
        provider_for(location)?.stat(location)
    }

    pub fn details(location: &Location) -> Result<Metadata, VfsError> {
        provider_for(location)?.details(location)
    }

    pub fn children(location: &Location) -> Result<Vec<Child>, VfsError> {
        provider_for(location)?.children(location)
    }

    pub fn open(location: &Location) -> Result<Box<dyn ReadSeek>, VfsError> {
        provider_for(location)?.open(location)
    }

    /// The most bytes `read` will return for one file. Its callers are a playlist text file (small by nature) and
    /// a non-local picture being decoded for a thumbnail, which must be whole in memory anyway — and which, past
    /// this size, would need well over a gigabyte decoded, so failing cleanly beats running out of memory trying.
    /// A caller that legitimately needs more than this should stream the file in chunks instead of raising the cap.
    pub const MAX_READ_BYTES: u64 = 256 * 1024 * 1024;

    /// All of the file's contents, at most `MAX_READ_BYTES`, stopping between chunks when `cancel` is cancelled.
    pub fn read(location: &Location) -> Result<Vec<u8>, VfsError> {
        read_cancellable_capped(location, &Cancel::new(), Some(MAX_READ_BYTES))
    }

    /// All of the file's contents, in chunks of at most 1 MiB, stopping between chunks when `cancel` is cancelled.
    /// No size cap: the caller takes responsibility for how much it holds.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn read_cancellable(location: &Location, cancel: &Cancel) -> Result<Vec<u8>, VfsError> {
        read_cancellable_capped(location, cancel, None)
    }

    fn read_cancellable_capped(location: &Location, cancel: &Cancel, cap: Option<u64>) -> Result<Vec<u8>, VfsError> {
        use gtk::gio::prelude::CancellableExt as _;
        use std::io::Read as _;

        let mut from = open(location)?;
        let mut contents = Vec::new();
        let mut buffer = vec![0; 1024 * 1024];
        loop {
            if cancel.is_cancelled() {
                return Err(VfsError::Cancelled);
            }
            match from.read(&mut buffer) {
                Ok(0) => return Ok(contents),
                Ok(read) => {
                    if let Some(limit) = cap {
                        if contents.len() as u64 + read as u64 > limit {
                            return Err(VfsError::Other(format!("{} is larger than {limit} bytes", location.display())));
                        }
                    }
                    contents.extend_from_slice(&buffer[..read]);
                }
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
                Err(err) => return Err(err.into()),
            }
        }
    }

    pub fn set_mode(location: &Location, mode: u32) -> Result<(), VfsError> {
        provider_for(location)?.set_mode(location, mode)
    }

    pub fn free_space(location: &Location) -> Option<u64> {
        provider_for(location).ok()?.free_space(location)
    }

    /// A still picture another system holds for the file at `location`, as encoded image bytes: its own
    /// filesystem first, then any that look files up wherever they are, as `enrich` does.
    pub fn remote_cover(location: &Location) -> Option<Vec<u8>> {
        let mut providers: Vec<Arc<dyn Provider>> = read_registry().providers.values().cloned().collect();
        providers.sort_by_key(|provider| !provider.capabilities().remote_cover);
        if let Some(own) = registered(location) {
            providers.retain(|provider| !Arc::ptr_eq(provider, &own));
            providers.insert(0, own);
        }
        providers
            .iter()
            .filter(|provider| provider.capabilities().remote_cover)
            .filter_map(|provider| provider.remote_cover(location))
            .find(|image| !image.is_empty())
    }

    pub fn local_copy(location: &Location) -> Result<PathBuf, VfsError> {
        local_copy_cancellable(location, &Cancel::new())
    }

    /// As `local_copy`, stopping between chunks when `cancel` is cancelled (the copy checks it per chunk).
    pub fn local_copy_cancellable(location: &Location, cancel: &Cancel) -> Result<PathBuf, VfsError> {
        if let Some(path) = location.as_local_path() {
            return Ok(path.to_path_buf());
        }
        local_copy_with(provider_for(location)?.as_ref(), location, cancel)
    }

    pub(super) fn local_copy_with(
        provider: &dyn Provider,
        location: &Location,
        cancel: &Cancel,
    ) -> Result<PathBuf, VfsError> {
        match provider.local_path(location) {
            Some(path) => Ok(path),
            None => cache::materialise(provider, location, &cache::folder(), cancel),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claimed_files_open_as_folders() {
        offer(
            "testzip",
            Some(ContainerClaim {
                scheme: "testzip".to_owned(),
                extensions: vec!["tzip".to_owned()],
                content_types: vec!["application/x-testzip".to_owned()],
            }),
            Vec::new(),
        );
        let by_name = Location::local("/a/b.TZIP");
        assert_eq!(container_for(&by_name, None), Some(Location::container("testzip", &by_name)));
        let by_type = Location::local("/a/b");
        assert!(container_for(&by_type, Some("application/x-testzip")).is_some());
        assert_eq!(container_for(&Location::local("/a/b.png"), Some("image/png")), None);
        offer("testzip", None, Vec::new());
        assert_eq!(container_for(&by_name, None), None);
    }

    #[test]
    fn a_cancelled_read_stops_and_a_small_file_reads_whole() {
        use gtk::gio::prelude::CancellableExt as _;

        let dir = std::env::temp_dir().join(format!("rsimgv-vfs-read-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("data.bin");
        std::fs::write(&file, b"contents").unwrap();
        let location = Location::local(&file);

        assert_eq!(blocking::read(&location).unwrap(), b"contents");
        let cancel = Cancel::new();
        cancel.cancel();
        assert_eq!(blocking::read_cancellable(&location, &cancel), Err(VfsError::Cancelled));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
