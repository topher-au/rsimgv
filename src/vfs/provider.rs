//! What a virtual filesystem has to do. A `Provider` serves the locations of one URI scheme. Its methods block, and are
//! called on worker threads, apart from `watch`, which is called on the main thread.

use std::any::Any;
use std::ffi::OsString;
use std::io::{Read, Seek};
use std::path::PathBuf;
use std::rc::Rc;

use gtk::{gio, glib};

use super::Location;

/// Stops a listing or a copy that is under way.
pub type Cancel = gio::Cancellable;

/// A file being read.
pub trait ReadSeek: Read + Seek + Send {}

impl<T: Read + Seek + Send> ReadSeek for T {}

/// Why an operation failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VfsError {
    NotFound,
    PermissionDenied,
    /// The place has to be mounted before it can be read.
    NotMounted,
    /// The provider cannot do this at all.
    Unsupported,
    Cancelled,
    /// No provider serves the location's scheme, with why not.
    Unavailable(String),
    Other(String),
}

impl std::fmt::Display for VfsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            VfsError::NotFound => f.write_str("No such file or folder"),
            VfsError::PermissionDenied => f.write_str("Permission denied"),
            VfsError::NotMounted => f.write_str("The location is not mounted"),
            VfsError::Unsupported => f.write_str("The operation is not supported here"),
            VfsError::Cancelled => f.write_str("The operation was cancelled"),
            VfsError::Unavailable(why) | VfsError::Other(why) => f.write_str(why),
        }
    }
}

impl std::error::Error for VfsError {}

impl From<std::io::Error> for VfsError {
    fn from(err: std::io::Error) -> Self {
        match err.kind() {
            std::io::ErrorKind::NotFound => VfsError::NotFound,
            std::io::ErrorKind::PermissionDenied => VfsError::PermissionDenied,
            std::io::ErrorKind::Unsupported => VfsError::Unsupported,
            _ => VfsError::Other(err.to_string()),
        }
    }
}

impl From<glib::Error> for VfsError {
    fn from(err: glib::Error) -> Self {
        match err.kind::<gio::IOErrorEnum>() {
            Some(gio::IOErrorEnum::NotFound) => VfsError::NotFound,
            Some(gio::IOErrorEnum::PermissionDenied) => VfsError::PermissionDenied,
            Some(gio::IOErrorEnum::NotMounted) => VfsError::NotMounted,
            Some(gio::IOErrorEnum::NotSupported) => VfsError::Unsupported,
            Some(gio::IOErrorEnum::Cancelled) => VfsError::Cancelled,
            _ => VfsError::Other(err.message().to_owned()),
        }
    }
}

/// What kind of thing a file is.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum FileKind {
    #[default]
    File,
    Directory,
    /// A link whose target is not followed or is gone.
    Symlink,
    Other,
}

/// What is known of one file. A provider fills in what it can; the rest stays empty.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Metadata {
    /// The name in its folder, as the filesystem spells it.
    pub name: OsString,
    /// The name to show.
    pub display_name: String,
    /// What the file is. For a link that is followed, what it points at.
    pub kind: FileKind,
    pub is_symlink: bool,
    pub size: u64,
    /// Seconds since the epoch.
    pub modified: Option<i64>,
    pub accessed: Option<i64>,
    pub created: Option<i64>,
    /// `None` leaves the type to be guessed from the name.
    pub content_type: Option<String>,
    /// Themed icon names, best first. Empty to use the content type's icon.
    pub icon_names: Vec<String>,
    pub hidden: bool,
    /// The permission bits of the file's mode.
    pub mode: Option<u32>,
    pub owner: Option<String>,
    pub group: Option<String>,
    pub group_id: Option<u32>,
    pub symlink_target: Option<String>,
    /// Where the file really is, for a listing that shows files from elsewhere. `None` for a file in the folder itself.
    pub location: Option<Location>,
    /// Tags another system knows the file by, such as a Stash scene's, in the order it gives them. Empty where
    /// none are known: an ordinary file has none.
    pub tags: Vec<String>,
    /// A rating from 1 to 100 another system knows the file by. `None` where it has none.
    pub rating: Option<u8>,
    /// Performers another system knows the file by, in the order it gives them, such as a Stash scene's.
    /// Empty where none are known.
    pub performers: Vec<String>,
    /// The title another system knows the file by, such as a Stash scene's, where it has one separate from
    /// its name in this filesystem. `None` where it has none: an ordinary file has none.
    pub title: Option<String>,
}

/// What another system knows of a file that the app does not hold itself, looked up on demand for the item in
/// front of the user: its tags, rating, and how it was watched there. Shown where the app's own records say
/// nothing, and never written back over them from here.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Enrichment {
    pub tags: Vec<String>,
    pub performers: Vec<String>,
    /// From 1 to 100.
    pub rating: Option<u8>,
    pub views: u64,
    pub watched_seconds: f64,
    /// The title another system knows the file by, such as a Stash scene's, where it has one.
    pub title: Option<String>,
}

impl Metadata {
    pub fn is_dir(&self) -> bool {
        self.kind == FileKind::Directory
    }

    pub fn is_file(&self) -> bool {
        self.kind == FileKind::File
    }
}

/// A name in a folder and what it is, without anything that costs more to find out.
#[derive(Debug, Clone, PartialEq)]
pub struct Child {
    pub name: OsString,
    /// What the entry itself is: a link is `Symlink`, whatever it points at.
    pub kind: FileKind,
}

/// A name in a folder and the room it takes, for adding up what folders hold.
#[derive(Debug, Clone, PartialEq)]
pub struct Usage {
    pub name: OsString,
    /// Whether it is a folder itself, rather than a link to one.
    pub is_dir: bool,
    pub size: u64,
}

/// A titled set of facts about a file that only its filesystem knows, as the properties dialog shows them.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PropertyGroup {
    pub title: String,
    /// Each fact's name and its value, in the order to show them.
    pub rows: Vec<(String, String)>,
}

/// What a provider can do beyond reading.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Capabilities {
    pub watch: bool,
    pub delete: bool,
    pub set_mode: bool,
    /// Whether a file's tags can be changed through `set_tags`.
    pub edit_tags: bool,
    /// Whether a file's performers can be changed through `set_performers`.
    pub edit_performers: bool,
    /// Whether a file's editable properties can be changed through `set_properties`.
    pub edit_properties: bool,
    /// Whether a file has a still picture another system holds for it, fetched through `remote_cover`
    /// and replaced through `set_remote_cover`, such as a Stash scene's cover image.
    pub remote_cover: bool,
}

/// How an editable property is edited.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PropertyKind {
    /// One line of text.
    #[default]
    Text,
    /// Several lines of text.
    Multiline,
    /// A choice of on or off; the value is `true` or `false`.
    Bool,
}

/// One property of a file that its filesystem lets the user change, as the property editor shows it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EditableProperty {
    /// The name the filesystem knows the property by, such as `title`.
    pub key: String,
    /// What the property is called where it is shown.
    pub label: String,
    /// Its value now, as text: for a `Bool` property, `true` or `false`.
    pub value: String,
    pub kind: PropertyKind,
}

/// What happened to a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    /// A file appeared.
    Added(Location),
    /// A file's contents or attributes changed.
    Changed(Location),
    /// A file is gone.
    Removed(Location),
    /// A file was moved or renamed.
    Moved { from: Location, to: Location },
    /// The place a location is on was unmounted, so it and everything under it is gone.
    Unmounted(Location),
}

/// Where a watch reports to, on the main thread.
pub type ChangeSink = Rc<dyn Fn(Change)>;

/// A watch on a folder, which ends when this is dropped.
pub type WatchGuard = Box<dyn Any>;

pub trait Provider: Send + Sync {
    fn capabilities(&self) -> Capabilities {
        Capabilities::default()
    }

    /// Gives the files in `dir` to `batch`, a few at a time.
    fn list(&self, dir: &Location, cancel: &Cancel, batch: &mut dyn FnMut(Vec<Metadata>)) -> Result<(), VfsError>;

    /// What the file at `location` is now. A link is followed.
    fn stat(&self, location: &Location) -> Result<Metadata, VfsError>;

    /// All there is to know of the file at `location`, with a link described as a link.
    fn details(&self, location: &Location) -> Result<Metadata, VfsError> {
        self.stat(location)
    }

    /// The names in `dir` and what each is. Cheaper than `list` where the provider can make it so.
    fn children(&self, dir: &Location) -> Result<Vec<Child>, VfsError> {
        let mut children = Vec::new();
        self.list(dir, &Cancel::new(), &mut |batch| {
            children.extend(batch.into_iter().map(|file| Child {
                kind: if file.is_symlink { FileKind::Symlink } else { file.kind },
                name: file.name,
            }));
        })?;
        Ok(children)
    }

    /// What each file in `dir` takes up, without following links, and whether all of them could be looked at.
    fn usage(&self, dir: &Location) -> Result<(Vec<Usage>, bool), VfsError> {
        let mut usage = Vec::new();
        self.list(dir, &Cancel::new(), &mut |batch| {
            usage.extend(batch.into_iter().map(|file| Usage {
                is_dir: file.is_dir() && !file.is_symlink,
                size: if file.is_symlink { 0 } else { file.size },
                name: file.name,
            }));
        })?;
        Ok((usage, true))
    }

    /// The file's contents.
    fn open(&self, location: &Location) -> Result<Box<dyn ReadSeek>, VfsError>;

    /// What else the filesystem knows of the file at `location`, beyond its metadata.
    fn properties(&self, _location: &Location) -> Result<Vec<PropertyGroup>, VfsError> {
        Ok(Vec::new())
    }

    /// The tags the file at `location` has, in the order the filesystem gives them. By default, what its
    /// metadata says.
    fn tags(&self, location: &Location) -> Result<Vec<String>, VfsError> {
        Ok(self.stat(location)?.tags)
    }

    /// Every tag `location` could be given, in the order to offer them. By default, only its own tags: a
    /// filesystem that knows tags another system holds says more.
    fn available_tags(&self, location: &Location) -> Result<Vec<String>, VfsError> {
        self.tags(location)
    }

    /// Gives the file at `location` exactly `tags`, taking away the ones it had that are not among them.
    fn set_tags(&self, _location: &Location, _tags: &[String]) -> Result<(), VfsError> {
        Err(VfsError::Unsupported)
    }

    /// The performers the file at `location` has, in the order the filesystem gives them. By default, what
    /// its metadata says.
    fn performers(&self, location: &Location) -> Result<Vec<String>, VfsError> {
        Ok(self.stat(location)?.performers)
    }

    /// Every performer `location` could be given, in the order to offer them. By default, only its own.
    fn available_performers(&self, location: &Location) -> Result<Vec<String>, VfsError> {
        self.performers(location)
    }

    /// Gives the file at `location` exactly `performers`, taking away the ones it had that are not among them.
    fn set_performers(&self, _location: &Location, _performers: &[String]) -> Result<(), VfsError> {
        Err(VfsError::Unsupported)
    }

    /// The properties of the file at `location` that can be changed through `set_properties`, with their
    /// values now. Empty where there are none to change.
    fn editable_properties(&self, _location: &Location) -> Result<Vec<EditableProperty>, VfsError> {
        Err(VfsError::Unsupported)
    }

    /// Gives the file at `location` the given properties, each a property's key and its new value as text:
    /// for a `Bool` property, `true` or `false`. Only the properties named are changed.
    fn set_properties(&self, _location: &Location, _properties: &[(String, String)]) -> Result<(), VfsError> {
        Err(VfsError::Unsupported)
    }

    /// A still picture another system holds for the file at `location`, as encoded image bytes, or `None`
    /// where it has none: such as a Stash scene's cover image, shown as a video's thumbnail where the
    /// user has chosen no frame of their own for it.
    fn remote_cover(&self, _location: &Location) -> Option<Vec<u8>> {
        None
    }

    /// Replaces the still picture another system holds for the file at `location`, given as encoded image
    /// bytes, with `image`.
    fn set_remote_cover(&self, _location: &Location, _image: &[u8]) -> Result<(), VfsError> {
        Err(VfsError::Unsupported)
    }

    /// Whether this provider can say more of a file at any location, through `enrich`: another system's
    /// records of a file that is also here, found by what the file is rather than where its own scheme puts it.
    fn has_enrich(&self) -> bool {
        false
    }

    /// What another system knows of the file at `location`, looked up through this provider, or `None` if it
    /// knows nothing of it. Asked of every provider, not only the file's own.
    fn enrich(&self, _location: &Location) -> Result<Option<Enrichment>, VfsError> {
        Ok(None)
    }

    /// What another system knows of each of `locations`, looked up through this provider in as few requests
    /// as it can, one entry per location in the same order. By default each is asked for on its own, as
    /// `enrich` asks.
    fn enrich_many(&self, locations: &[Location]) -> Result<Vec<Option<Enrichment>>, VfsError> {
        locations.iter().map(|location| self.enrich(location)).collect()
    }

    /// A path at which other programs can read the file, if it has one.
    fn local_path(&self, _location: &Location) -> Option<PathBuf> {
        None
    }

    /// Deletes the file at `location` for good.
    fn delete(&self, _location: &Location) -> Result<(), VfsError> {
        Err(VfsError::Unsupported)
    }

    /// Sets the permission bits of the file at `location`.
    fn set_mode(&self, _location: &Location, _mode: u32) -> Result<(), VfsError> {
        Err(VfsError::Unsupported)
    }

    /// The bytes free where `location` is, if that is known.
    fn free_space(&self, _location: &Location) -> Option<u64> {
        None
    }

    /// Reports changes to the files in `dir` to `sink` until the guard is dropped. `None` if it cannot be watched.
    fn watch(&self, _dir: &Location, _sink: ChangeSink) -> Option<WatchGuard> {
        None
    }
}
