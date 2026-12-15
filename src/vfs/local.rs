//! The local filesystem. Listing and queries go through GIO, which knows content types, icons and hidden files.

use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use gio::prelude::*;
use gtk::{gio, glib};

use super::gio_info::{self, metadata_from_info};
use super::{
    Cancel, Capabilities, Change, ChangeSink, Child, FileKind, Location, Metadata, Provider, ReadSeek, VfsError,
    Usage, WatchGuard,
};

pub struct LocalProvider;

fn path_of(location: &Location) -> Result<&Path, VfsError> {
    location.as_local_path().ok_or(VfsError::Unsupported)
}

impl Provider for LocalProvider {
    fn capabilities(&self) -> Capabilities {
        Capabilities { watch: true, delete: true, set_mode: true, edit_tags: false, edit_performers: false, edit_properties: false, remote_cover: false }
    }

    fn list(&self, dir: &Location, cancel: &Cancel, batch: &mut dyn FnMut(Vec<Metadata>)) -> Result<(), VfsError> {
        gio_info::list(&gio::File::for_path(path_of(dir)?), cancel, batch)
    }

    fn stat(&self, location: &Location) -> Result<Metadata, VfsError> {
        gio_info::stat(&gio::File::for_path(path_of(location)?))
    }

    fn details(&self, location: &Location) -> Result<Metadata, VfsError> {
        let path = path_of(location)?;
        let info = gio::File::for_path(path).query_info(
            gio_info::DETAIL_ATTRIBUTES,
            gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS,
            gio::Cancellable::NONE,
        )?;
        let mut metadata = metadata_from_info(&info);
        if let Some(name) = path.file_name() {
            metadata.name = name.to_os_string();
        }
        // A link is described by what it points at, as Nautilus does, except for the link itself.
        if metadata.is_symlink {
            if let Ok(target) = std::fs::metadata(path) {
                metadata.kind = if target.is_dir() { FileKind::Directory } else { FileKind::File };
            }
        }
        metadata.group_id = std::fs::symlink_metadata(path).ok().map(|meta| meta.gid());
        Ok(metadata)
    }

    fn children(&self, dir: &Location) -> Result<Vec<Child>, VfsError> {
        let read = std::fs::read_dir(path_of(dir)?)?;
        Ok(read
            .flatten()
            .map(|entry| {
                let kind = match entry.file_type() {
                    Ok(kind) if kind.is_dir() => FileKind::Directory,
                    Ok(kind) if kind.is_file() => FileKind::File,
                    Ok(kind) if kind.is_symlink() => FileKind::Symlink,
                    _ => FileKind::Other,
                };
                Child { name: entry.file_name(), kind }
            })
            .collect())
    }

    fn usage(&self, dir: &Location) -> Result<(Vec<Usage>, bool), VfsError> {
        let mut usage = Vec::new();
        let mut complete = true;
        for entry in std::fs::read_dir(path_of(dir)?)? {
            let Ok(entry) = entry else {
                complete = false;
                continue;
            };
            match entry.file_type() {
                Ok(kind) => {
                    let size = if kind.is_dir() { 0 } else { entry.metadata().map_or(0, |metadata| metadata.len()) };
                    usage.push(Usage { name: entry.file_name(), is_dir: kind.is_dir(), size });
                }
                Err(_) => complete = false,
            }
        }
        Ok((usage, complete))
    }

    fn open(&self, location: &Location) -> Result<Box<dyn ReadSeek>, VfsError> {
        let path = path_of(location)?;
        // Opening a pipe or a device could wait for ever.
        if !std::fs::metadata(path)?.is_file() {
            return Err(VfsError::Other("Not a regular file".to_owned()));
        }
        Ok(Box::new(std::fs::File::open(path)?))
    }

    fn local_path(&self, location: &Location) -> Option<PathBuf> {
        location.as_local_path().map(Path::to_path_buf)
    }

    fn delete(&self, location: &Location) -> Result<(), VfsError> {
        Ok(std::fs::remove_file(path_of(location)?)?)
    }

    fn set_mode(&self, location: &Location, mode: u32) -> Result<(), VfsError> {
        gio_info::set_mode(&gio::File::for_path(path_of(location)?), mode)
    }

    fn free_space(&self, location: &Location) -> Option<u64> {
        gio_info::free_space(&gio::File::for_path(location.as_local_path()?))
    }

    fn watch(&self, dir: &Location, sink: ChangeSink) -> Option<WatchGuard> {
        let path = dir.as_local_path()?;
        let guard = Monitor::new(gio::File::for_path(path), dir.clone(), sink, |file| file.path().map(Location::local));
        guard.is_watching().then(|| Box::new(guard) as WatchGuard)
    }
}

/// A GIO watch on one folder, which reports what happens in it as changes to locations.
pub struct Monitor {
    monitor: Option<(gio::FileMonitor, glib::SignalHandlerId)>,
    /// Tells when the folder's mount goes away, which some backends never say through the folder's own events.
    mounts: Option<(gio::VolumeMonitor, glib::SignalHandlerId)>,
}

impl Monitor {
    /// Watches `folder`, which is `dir`. `locate` names the location of a file the monitor reports.
    pub fn new(folder: gio::File, dir: Location, sink: ChangeSink, locate: fn(&gio::File) -> Option<Location>) -> Self {
        let flags = gio::FileMonitorFlags::WATCH_MOUNTS | gio::FileMonitorFlags::WATCH_MOVES;
        let monitor = folder.monitor_directory(flags, gio::Cancellable::NONE).ok().map(|monitor| {
            let sink = sink.clone();
            let id = monitor.connect_changed(move |_, child, other, event| {
                let Some(child) = locate(child) else { return };
                let other = other.and_then(locate);
                if let Some(change) = change_from_event(event, child, other) {
                    sink(change);
                }
            });
            (monitor, id)
        });

        let volumes = gio::VolumeMonitor::get();
        let id = volumes.connect_mount_removed(move |_, mount| {
            let root = mount.root();
            if folder.equal(&root) || folder.has_prefix(&root) {
                sink(Change::Unmounted(dir.clone()));
            }
        });
        Self { monitor, mounts: Some((volumes, id)) }
    }

    pub fn is_watching(&self) -> bool {
        self.monitor.is_some()
    }
}

impl Drop for Monitor {
    fn drop(&mut self) {
        if let Some((monitor, id)) = self.monitor.take() {
            monitor.disconnect(id);
            monitor.cancel();
        }
        if let Some((volumes, id)) = self.mounts.take() {
            volumes.disconnect(id);
        }
    }
}

/// The change that a monitor's `event` on `child` is, if it is one. `other` is the second file of a move.
pub fn change_from_event(event: gio::FileMonitorEvent, child: Location, other: Option<Location>) -> Option<Change> {
    use gio::FileMonitorEvent as Event;
    match event {
        Event::AttributeChanged | Event::ChangesDoneHint => Some(Change::Changed(child)),
        Event::Created => Some(Change::Added(child)),
        Event::Deleted => Some(Change::Removed(child)),
        Event::Unmounted => Some(Change::Unmounted(child)),
        // A move from outside the watched folder has no source to name, so it is an addition.
        Event::MovedIn => Some(match other {
            Some(from) => Change::Moved { from, to: child },
            None => Change::Added(child),
        }),
        Event::MovedOut | Event::Renamed => Some(match other {
            Some(to) => Change::Moved { from: child, to },
            None => Change::Removed(child),
        }),
        // `Changed` is a write in progress: `ChangesDoneHint` tells when it is over.
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_become_changes() {
        use gio::FileMonitorEvent as Event;
        let (a, b) = (Location::local("/d/a"), Location::local("/d/b"));
        let change = |event, child: &Location, other: Option<&Location>| change_from_event(event, child.clone(), other.cloned());
        assert_eq!(change(Event::Created, &a, None), Some(Change::Added(a.clone())));
        assert_eq!(change(Event::Deleted, &a, None), Some(Change::Removed(a.clone())));
        assert_eq!(change(Event::ChangesDoneHint, &a, None), Some(Change::Changed(a.clone())));
        assert_eq!(change(Event::Changed, &a, None), None);
        let moved = Some(Change::Moved { from: a.clone(), to: b.clone() });
        assert_eq!(change(Event::Renamed, &a, Some(&b)), moved);
        assert_eq!(change(Event::MovedIn, &b, Some(&a)), moved);
        assert_eq!(change(Event::MovedOut, &a, Some(&b)), moved);
        assert_eq!(change(Event::MovedIn, &b, None), Some(Change::Added(b.clone())));
        assert_eq!(change(Event::MovedOut, &a, None), Some(Change::Removed(a.clone())));
        assert_eq!(change(Event::Unmounted, &a, None), Some(Change::Unmounted(a.clone())));
    }
}
