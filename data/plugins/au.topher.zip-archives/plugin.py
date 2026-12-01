"""Zip and CBZ archives as folders.

A location inside an archive is ``zip:<the archive's location>!/<path inside>``. The archive is read through
``rsimgv.vfs``, so it may be anywhere rsimgv can read: on this computer, on a mounted server, or inside another
archive. Archives are only read, never written.
"""

import io
import time
import zipfile
from collections import OrderedDict

import rsimgv

# Archives kept open, so their directories are not read again for every file.
MAX_ARCHIVES = 8
# A file inside an archive no larger than this is unpacked into memory, where reading any part of it is cheap.
# A larger one is unpacked as it is read, and going backwards in it starts again from its beginning.
IN_MEMORY = 64 * 1024 * 1024


class Archive:
    """An open archive and the folders its files make up."""

    def __init__(self, uri):
        self.zip = zipfile.ZipFile(rsimgv.vfs.open(uri))
        # Each folder's path, with the entries in it by name. A folder's entry is None.
        self.folders = {"": {}}
        for info in self.zip.infolist():
            parts = [part for part in info.filename.split("/") if part not in ("", ".")]
            # A name that climbs out of the archive is left out.
            if not parts or ".." in parts:
                continue
            # An archive need not list its folders, so they are made from the paths of its files.
            depth = len(parts) if info.is_dir() else len(parts) - 1
            for end in range(1, depth + 1):
                parent, path = "/".join(parts[: end - 1]), "/".join(parts[:end])
                self.folders.setdefault(path, {})
                self.folders[parent][parts[end - 1]] = None
            if not info.is_dir():
                parent = "/".join(parts[:-1])
                # A folder and a file of one name cannot both be shown, and the folder holds more.
                if "/".join(parts) not in self.folders:
                    self.folders[parent][parts[-1]] = info

    def entry(self, path):
        """The entry at ``path``: a file's ``ZipInfo``, or None for a folder."""
        if path in self.folders:
            return None
        parent, _, name = path.rpartition("/")
        try:
            return self.folders[parent][name]
        except KeyError:
            raise FileNotFoundError(path) from None


def modified(info):
    try:
        return time.mktime(info.date_time + (0, 0, -1))
    except (OverflowError, ValueError):
        return None


def describe(name, info):
    if info is None:
        return {"name": name, "is_dir": True}
    return {"name": name, "size": info.file_size, "modified": modified(info)}


class ZipFilesystem:
    """Serves the ``zip`` scheme. rsimgv calls one method at a time, so nothing here needs a lock."""

    def __init__(self):
        # Archives by location, each with the time and size it was read at. The least recently used comes first.
        self.archives = OrderedDict()

    def archive(self, uri):
        found = rsimgv.vfs.stat(uri)
        stamp = (found["modified"], found["size"])
        cached = self.archives.pop(uri, None)
        if cached is None or cached[0] != stamp:
            # Files still being read keep an archive that is let go alive until they are closed.
            cached = (stamp, Archive(uri))
        self.archives[uri] = cached
        while len(self.archives) > MAX_ARCHIVES:
            self.archives.popitem(last=False)
        return cached[1]

    def find(self, uri):
        outer, path = rsimgv.vfs.split(uri)
        return self.archive(outer), path

    def list(self, uri):
        archive, path = self.find(uri)
        if path not in archive.folders:
            archive.entry(path)
            raise NotADirectoryError(uri)
        for name, info in archive.folders[path].items():
            yield describe(name, info)

    def stat(self, uri):
        archive, path = self.find(uri)
        info = archive.entry(path)
        # The archive's root goes by the archive's name, which rsimgv knows.
        described = describe(path.rpartition("/")[2], info)
        if not path:
            del described["name"]
        return described

    def open(self, uri):
        archive, path = self.find(uri)
        info = archive.entry(path)
        if info is None:
            raise IsADirectoryError(uri)
        if info.flag_bits & 0x1:
            raise PermissionError(f"{uri} is encrypted")
        if info.file_size <= IN_MEMORY:
            return io.BytesIO(archive.zip.read(info))
        return archive.zip.open(info)

    def close(self):
        self.archives.clear()


class Plugin:
    def __init__(self):
        self.filesystem = ZipFilesystem()

    def activate(self, host):
        pass

    def deactivate(self):
        self.filesystem.close()

    def create_filesystem(self, scheme):
        return self.filesystem
