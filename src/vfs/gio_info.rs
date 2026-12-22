//! The GIO calls shared by the providers that read through GIO.

use gio::prelude::*;
use gtk::gio;

use super::{Cancel, FileKind, Metadata, VfsError};

/// The attributes read for every file listed.
pub const LIST_ATTRIBUTES: &str = "standard::name,standard::display-name,standard::type,standard::size,\
standard::icon,standard::content-type,standard::is-hidden,standard::is-symlink,time::modified,time::created";

/// The attributes read to describe one file fully.
pub const DETAIL_ATTRIBUTES: &str = "standard::name,standard::display-name,standard::type,standard::size,\
standard::icon,standard::content-type,standard::is-hidden,standard::is-symlink,standard::symlink-target,time::modified,\
time::access,time::created,unix::mode,unix::uid,unix::gid,owner::user,owner::group";

/// Files given per batch, as Nautilus does.
pub const BATCH_SIZE: usize = 100;

/// What `info` says, for the attributes it has.
pub fn metadata_from_info(info: &gio::FileInfo) -> Metadata {
    let has = |attribute: &str| info.has_attribute(attribute);
    let string = |attribute: &str| has(attribute).then(|| info.attribute_string(attribute)).flatten().map(String::from);
    let seconds = |attribute: &str| has(attribute).then(|| info.attribute_uint64(attribute) as i64);
    let name = if has("standard::name") { info.name().into_os_string() } else { Default::default() };
    let kind = if has("standard::type") {
        match info.file_type() {
            gio::FileType::Directory | gio::FileType::Mountable => FileKind::Directory,
            gio::FileType::Regular | gio::FileType::Shortcut => FileKind::File,
            gio::FileType::SymbolicLink => FileKind::Symlink,
            _ => FileKind::Other,
        }
    } else {
        FileKind::Other
    };
    let icon_names = has("standard::icon")
        .then(|| info.icon())
        .flatten()
        .and_then(|icon| icon.downcast::<gio::ThemedIcon>().ok())
        .map(|icon| icon.names().into_iter().map(String::from).collect())
        .unwrap_or_default();
    Metadata {
        display_name: string("standard::display-name").unwrap_or_else(|| name.to_string_lossy().into_owned()),
        name,
        kind,
        is_symlink: has("standard::is-symlink") && info.is_symlink(),
        size: if has("standard::size") { info.size().max(0) as u64 } else { 0 },
        modified: seconds("time::modified"),
        accessed: seconds("time::access"),
        created: seconds("time::created"),
        content_type: string("standard::content-type"),
        icon_names,
        hidden: has("standard::is-hidden") && info.is_hidden(),
        mode: has("unix::mode").then(|| info.attribute_uint32("unix::mode") & 0o7777),
        owner: string("owner::user"),
        group: string("owner::group"),
        group_id: has("unix::gid").then(|| info.attribute_uint32("unix::gid")),
        symlink_target: has("standard::symlink-target")
            .then(|| info.symlink_target())
            .flatten()
            .map(|target| target.to_string_lossy().into_owned()),
        location: None,
        tags: Vec::new(),
        rating: None,
        performers: Vec::new(),
        title: None,
    }
}

pub fn list(dir: &gio::File, cancel: &Cancel, batch: &mut dyn FnMut(Vec<Metadata>)) -> Result<(), VfsError> {
    let files = dir.enumerate_children(LIST_ATTRIBUTES, gio::FileQueryInfoFlags::NONE, Some(cancel))?;
    let mut pending = Vec::with_capacity(BATCH_SIZE);
    while let Some(info) = files.next_file(Some(cancel))? {
        pending.push(metadata_from_info(&info));
        if pending.len() == BATCH_SIZE {
            batch(std::mem::replace(&mut pending, Vec::with_capacity(BATCH_SIZE)));
        }
    }
    if !pending.is_empty() {
        batch(pending);
    }
    Ok(())
}

pub fn stat(file: &gio::File) -> Result<Metadata, VfsError> {
    let info = file.query_info(LIST_ATTRIBUTES, gio::FileQueryInfoFlags::NONE, gio::Cancellable::NONE)?;
    let mut metadata = metadata_from_info(&info);
    if let Some(name) = file.basename() {
        metadata.name = name.into_os_string();
    }
    Ok(metadata)
}

pub fn set_mode(file: &gio::File, mode: u32) -> Result<(), VfsError> {
    Ok(file.set_attribute_uint32("unix::mode", mode, gio::FileQueryInfoFlags::NONE, gio::Cancellable::NONE)?)
}

pub fn free_space(file: &gio::File) -> Option<u64> {
    let info = file.query_filesystem_info("filesystem::free", gio::Cancellable::NONE).ok()?;
    info.has_attribute("filesystem::free").then(|| info.attribute_uint64("filesystem::free"))
}
