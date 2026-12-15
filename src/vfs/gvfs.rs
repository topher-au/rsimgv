//! The filesystems GIO reaches by URI, which GVfs provides: SFTP, SMB, MTP, WebDAV, the trash and so on. A place
//! that has to be mounted says so, and `mount` mounts it.

use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;

use gio::prelude::*;
use gtk::{gio, glib};

use super::gio_info::{self, metadata_from_info};
use super::local::Monitor;
use super::{
    Cancel, Capabilities, ChangeSink, Location, Metadata, Provider, ReadSeek, VfsError, WatchGuard,
};

/// Schemes GIO knows that the app does not take as filesystems: local files have their own provider, web addresses are
/// not folders, and resources are the app's own.
const LEFT_OUT: [&str; 4] = ["file", "http", "https", "resource"];

/// The URI schemes this provider serves on this system.
pub fn schemes() -> Vec<String> {
    gio::Vfs::default()
        .supported_uri_schemes()
        .into_iter()
        .map(|scheme| scheme.to_string())
        .filter(|scheme| !LEFT_OUT.contains(&scheme.as_str()))
        .collect()
}

pub struct GioProvider;

fn file(location: &Location) -> gio::File {
    gio::File::for_uri(location.uri())
}

impl Provider for GioProvider {
    fn capabilities(&self) -> Capabilities {
        // What a particular place allows is only found out by trying.
        Capabilities { watch: true, delete: true, set_mode: true, edit_tags: false, edit_performers: false, edit_properties: false, remote_cover: false }
    }

    fn list(&self, dir: &Location, cancel: &Cancel, batch: &mut dyn FnMut(Vec<Metadata>)) -> Result<(), VfsError> {
        gio_info::list(&file(dir), cancel, batch)
    }

    fn stat(&self, location: &Location) -> Result<Metadata, VfsError> {
        gio_info::stat(&file(location))
    }

    fn details(&self, location: &Location) -> Result<Metadata, VfsError> {
        let file = file(location);
        let info = file.query_info(
            gio_info::DETAIL_ATTRIBUTES,
            gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS,
            gio::Cancellable::NONE,
        )?;
        let mut metadata = metadata_from_info(&info);
        if let Some(name) = location.file_name() {
            metadata.name = name;
        }
        Ok(metadata)
    }

    fn open(&self, location: &Location) -> Result<Box<dyn ReadSeek>, VfsError> {
        Ok(Box::new(Stream(file(location).read(gio::Cancellable::NONE)?)))
    }

    /// The path GVfs shows a mounted file at, if its FUSE filesystem is running.
    fn local_path(&self, location: &Location) -> Option<PathBuf> {
        file(location).path()
    }

    fn delete(&self, location: &Location) -> Result<(), VfsError> {
        Ok(file(location).delete(gio::Cancellable::NONE)?)
    }

    fn set_mode(&self, location: &Location, mode: u32) -> Result<(), VfsError> {
        gio_info::set_mode(&file(location), mode)
    }

    fn free_space(&self, location: &Location) -> Option<u64> {
        gio_info::free_space(&file(location))
    }

    fn watch(&self, dir: &Location, sink: ChangeSink) -> Option<WatchGuard> {
        let monitor = Monitor::new(file(dir), dir.clone(), sink, |file| Location::from_uri(&file.uri()));
        monitor.is_watching().then(|| Box::new(monitor) as WatchGuard)
    }
}

/// A file GIO is reading, as a Rust reader.
struct Stream(gio::FileInputStream);

// SAFETY: a GInputStream may be used from any thread, so long as only one uses it at a time, which the exclusive
// borrows of `Read` and `Seek` ensure; the stream is never shared.
unsafe impl Send for Stream {}

fn io_error(err: glib::Error) -> std::io::Error {
    std::io::Error::other(err.to_string())
}

impl Read for Stream {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let read = self.0.upcast_ref::<gio::InputStream>().read_bytes(buffer.len(), gio::Cancellable::NONE).map_err(io_error)?;
        buffer[..read.len()].copy_from_slice(&read);
        Ok(read.len())
    }
}

impl Seek for Stream {
    fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
        let (offset, kind) = match to {
            SeekFrom::Start(offset) => {
                (i64::try_from(offset).map_err(std::io::Error::other)?, glib::SeekType::Set)
            }
            SeekFrom::Current(offset) => (offset, glib::SeekType::Cur),
            SeekFrom::End(offset) => (offset, glib::SeekType::End),
        };
        self.0.seek(offset, kind, gio::Cancellable::NONE).map_err(io_error)?;
        Ok(self.0.tell() as u64)
    }
}

/// Mounts the place `location` is on, asking over `parent` for a password or whatever else that takes. A place already
/// mounted is a success.
pub async fn mount(location: &Location, parent: Option<&gtk::Window>) -> Result<(), glib::Error> {
    let operation = gtk::MountOperation::new(parent);
    let mounted = file(location).mount_enclosing_volume_future(gio::MountMountFlags::NONE, Some(&operation)).await;
    match mounted {
        Err(err) if err.matches(gio::IOErrorEnum::AlreadyMounted) => Ok(()),
        other => other,
    }
}
