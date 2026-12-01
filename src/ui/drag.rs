//! Drag and drop of files with other applications. Files travel as a list of paths, which other applications
//! receive as the `text/uri-list` of their locations; a list dropped here is read back the same way.

use gtk::prelude::*;
use gtk::{gdk, gio, glib};

use crate::vfs::{self, Location};

/// The content of a drag carrying `paths`, as files. A file other applications have no way to reach, such as one only a
/// plugin can read, is left out.
pub fn file_list(paths: &[Location]) -> gdk::ContentProvider {
    let files: Vec<gio::File> = paths.iter().filter_map(vfs::to_gio).collect();
    gdk::ContentProvider::for_value(&gdk::FileList::from_array(&files).to_value())
}

/// The locations of the files in a dropped value, or none if it holds no files.
pub fn dropped_paths(value: &glib::Value) -> Vec<Location> {
    value
        .get::<gdk::FileList>()
        .map(|list| list.files().iter().filter_map(vfs::from_gio).collect())
        .unwrap_or_default()
}
