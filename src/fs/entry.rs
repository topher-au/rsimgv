//! A file or folder shown in the browse view.

use std::cell::{Cell, OnceCell, RefCell};

use gtk::{gio, glib};
use gtk::glib::subclass::prelude::*;

use crate::vfs::{FileKind, Location, Metadata};

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct FileEntry {
        pub(super) location: OnceCell<Location>,
        pub(super) info: OnceCell<gio::FileInfo>,
        /// The display name, kept so that sorting compares names without making a copy of each one.
        pub(super) name: OnceCell<String>,
        /// The file's own name in its folder, as the filesystem spells it, which sorting by filename compares.
        pub(super) filename: OnceCell<String>,
        /// The tags another system knows the file by, as its metadata gave them. Kept mutable, as tags can be
        /// changed while the entry is shown.
        pub(super) tags: RefCell<Vec<String>>,
        /// A rating from 1 to 100 another system knows the file by, if it gave one.
        pub(super) rating: Cell<Option<u8>>,
        /// Performers another system knows the file by, as its metadata gave them.
        pub(super) performers: RefCell<Vec<String>>,
        /// The title another system knows the file by, such as a Stash scene's, where it has one: from its
        /// metadata, or looked up later for a file the listing knew nothing of.
        pub(super) title: RefCell<Option<String>>,
        /// Whether a remote title has been looked up for this entry, so it is not looked up again each time
        /// the entry is shown.
        pub(super) title_checked: Cell<bool>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for FileEntry {
        const NAME: &'static str = "RsimgvFileEntry";
        type Type = super::FileEntry;
    }

    impl ObjectImpl for FileEntry {}
}

glib::wrapper! {
    pub struct FileEntry(ObjectSubclass<imp::FileEntry>);
}

impl FileEntry {
    /// The entry for the file at `location` that `metadata` describes.
    pub fn new(location: Location, metadata: &Metadata) -> Self {
        let entry: Self = glib::Object::new();
        let info = file_info(metadata);
        let _ = entry.imp().name.set(info.display_name().to_string());
        let _ = entry.imp().filename.set(info.name().to_string_lossy().into_owned());
        *entry.imp().tags.borrow_mut() = metadata.tags.clone();
        entry.imp().rating.set(metadata.rating);
        *entry.imp().performers.borrow_mut() = metadata.performers.clone();
        let title = metadata.title.clone().map(|title| title.trim().to_owned()).filter(|title| !title.is_empty());
        entry.imp().title_checked.set(title.is_some());
        *entry.imp().title.borrow_mut() = title;
        let _ = entry.imp().location.set(location);
        let _ = entry.imp().info.set(info);
        entry
    }

    pub fn location(&self) -> &Location {
        self.imp().location.get().expect("location is set in new")
    }

    pub fn info(&self) -> &gio::FileInfo {
        self.imp().info.get().expect("info is set in new")
    }

    pub fn name(&self) -> String {
        self.sort_name().to_owned()
    }

    /// The display name, borrowed.
    pub fn sort_name(&self) -> &str {
        self.imp().name.get().expect("name is set in new")
    }

    /// The file's own name in its folder, borrowed: what sorting by filename compares, and what a file
    /// with no title falls back to when sorting by title.
    pub fn filename(&self) -> &str {
        self.imp().filename.get().expect("filename is set in new")
    }

    /// The tags another system knows the file by, such as a Stash scene's. Empty where none are known.
    pub fn tags(&self) -> Vec<String> {
        self.imp().tags.borrow().clone()
    }

    /// Gives the entry these tags, as they were changed elsewhere.
    pub fn set_tags(&self, tags: Vec<String>) {
        *self.imp().tags.borrow_mut() = tags;
    }

    /// A rating from 1 to 100 another system knows the file by, if it gave one.
    pub fn rating(&self) -> Option<u8> {
        self.imp().rating.get()
    }

    /// Gives the entry this rating, as it was looked up elsewhere.
    pub fn set_rating(&self, rating: Option<u8>) {
        self.imp().rating.set(rating);
    }

    /// Performers another system knows the file by, such as a Stash scene's. Empty where none are known.
    pub fn performers(&self) -> Vec<String> {
        self.imp().performers.borrow().clone()
    }

    /// Gives the entry these performers, as they were changed or looked up elsewhere.
    pub fn set_performers(&self, performers: Vec<String>) {
        *self.imp().performers.borrow_mut() = performers;
    }

    /// The title another system knows the file by, such as a Stash scene's, where one was given or looked up.
    pub fn title(&self) -> Option<String> {
        self.imp().title.borrow().clone()
    }

    /// Whether a remote title has been looked up for this entry.
    pub fn title_checked(&self) -> bool {
        self.imp().title_checked.get()
    }

    /// Notes that a remote title has been looked up for this entry, so it is not looked up again.
    pub fn set_title_checked(&self) {
        self.imp().title_checked.set(true);
    }

    /// Gives the entry this title, as it was looked up or changed elsewhere.
    pub fn set_title(&self, title: Option<String>) {
        *self.imp().title.borrow_mut() = title.map(|title| title.trim().to_owned()).filter(|title| !title.is_empty());
        self.imp().title_checked.set(true);
    }

    /// The name to show for the entry: its remote title where remote titles are shown and it has one, and
    /// otherwise its name in its folder. Sorting and selecting still go by that name.
    pub fn shown_name(&self, remote_titles: bool) -> String {
        if remote_titles {
            if let Some(title) = self.title() {
                return title;
            }
        }
        self.name()
    }

    pub fn is_dir(&self) -> bool {
        self.info().file_type() == gio::FileType::Directory
    }

    pub fn size(&self) -> i64 {
        self.info().size()
    }

    /// When the entry was last modified, in seconds since the epoch.
    pub fn modified(&self) -> u64 {
        self.info().attribute_uint64("time::modified")
    }

    /// When the entry was created, in seconds since the epoch, where the filesystem says. Unlike the
    /// modification time, a listing may not know it at all.
    pub fn created(&self) -> Option<u64> {
        let info = self.info();
        info.has_attribute("time::created").then(|| info.attribute_uint64("time::created")).filter(|created| *created > 0)
    }

    /// The content type, or empty if the listing did not give one.
    pub fn content_type(&self) -> String {
        self.info().attribute_string("standard::content-type").map(|kind| kind.to_string()).unwrap_or_default()
    }
}

/// `metadata` as GIO describes a file, with the content type and icon filled in where it has none.
fn file_info(metadata: &Metadata) -> gio::FileInfo {
    let info = gio::FileInfo::new();
    info.set_name(&metadata.name);
    info.set_display_name(&metadata.display_name);
    info.set_file_type(match metadata.kind {
        FileKind::File => gio::FileType::Regular,
        FileKind::Directory => gio::FileType::Directory,
        FileKind::Symlink => gio::FileType::SymbolicLink,
        FileKind::Other => gio::FileType::Special,
    });
    info.set_size(metadata.size as i64);
    info.set_is_hidden(metadata.hidden);
    info.set_is_symlink(metadata.is_symlink);
    if let Some(modified) = metadata.modified {
        info.set_attribute_uint64("time::modified", modified.max(0) as u64);
    }
    if let Some(created) = metadata.created {
        info.set_attribute_uint64("time::created", created.max(0) as u64);
    }
    let content_type = match &metadata.content_type {
        Some(content_type) => content_type.clone(),
        None if metadata.is_dir() => "inode/directory".to_owned(),
        None => gio::content_type_guess(Some(std::path::Path::new(&metadata.name)), None::<&[u8]>).0.to_string(),
    };
    info.set_content_type(&content_type);
    if metadata.icon_names.is_empty() {
        info.set_icon(&gio::content_type_get_icon(&content_type));
    } else {
        let names: Vec<&str> = metadata.icon_names.iter().map(String::as_str).collect();
        info.set_icon(&gio::ThemedIcon::from_names(&names));
    }
    info
}
