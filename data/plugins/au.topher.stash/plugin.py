"""A Stash server as a filesystem.

The tree under ``stash:///`` is::

    Scenes/                       every scene
    Images/                       every image
    Galleries/<title> [id]/       the gallery's images
    Performers/<name> [id]/       the performer's scenes and images
    Studios/<name> [id]/          the studio's scenes and images
    Tags/<name> [id]/             the scenes and images with the tag
    Saved Filters/<name> [id]/    the scenes or images that saved filter finds, or, for a filter of another
                                  kind, the performers, studios, tags, galleries or groups it finds

A file is named ``<title> [s12].mp4`` for scene 12, or ``<title> [i34].jpg`` for image 34. The id in the name is all
that is needed to find the file again, so bookmarks and playlists keep working when a title changes.

The files are read only. Stash is asked through its GraphQL interface, and files are read over HTTP, unless the file
Stash names is also on this computer with the same oshash, in which case it is read from the disk. A file's
properties show everything the server says of it, which ``stash_details.py`` works out. What is changed in Stash is the
rating, the plays, the time watched and the ``Favourite`` tag of a scene, which ``stash_sync.py`` brings to what
rsimgv holds of the file — rsimgv is the truth, and nothing is read back — whether the file is read from Stash or is a
copy on this computer. Its **Export all data to Stash** action, and the button of the same name in its settings, sends
everything rsimgv holds at once. A scene's or image's tags are among what rsimgv shows of it, and can be changed
there: the **Edit Tags** action offers every tag on the server. Its title is shown for a file on this computer that
the server also has, where rsimgv is asked to show remote titles, and its other properties — code, details, date and
so on — can be changed through the **Edit Properties** action. A scene's cover image is shown as its thumbnail where
no frame was chosen for it locally, and a frame chosen locally is sent to the server as its cover.

The plugin also listens for a WebSocket connection from Stash itself (``stash_ws.py``; WEBSOCKET.md in this
directory describes the protocol for whoever implements the Stash side): Stash can monitor its connection to rsimgv,
run host methods and MCP calls over it, and rsimgv tells it what the viewer shows and can send it commands -- the
**Open in Stash** action sends ``open_media``, telling Stash to open its page for the file in the viewer.
"""

import base64
import hashlib
import importlib
import io
import json
import os
import re
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
from datetime import datetime

import rsimgv
import stash_details
import stash_sync
import stash_ws

# rsimgv reloads only this file's module, so a changed helper is read again here.
importlib.reload(stash_details)
importlib.reload(stash_sync)
importlib.reload(stash_ws)

SCHEME_ROOT = "stash:///"
# Items asked for at a time while listing.
PAGE = 500
# How long what Stash said of a file is believed before it is asked again.
FRESH_SECONDS = 300
# Files remembered at most.
MAX_REMEMBERED = 50_000
# An image no larger than this is downloaded whole when it is opened.
IN_MEMORY = 64 * 1024 * 1024
# A forward seek this short is read through rather than asked for again.
SKIP_AHEAD = 256 * 1024

VIDEO_EXTENSIONS = {
    ".3gp", ".avi", ".flv", ".m2ts", ".m4v", ".mkv", ".mov", ".mp4", ".mpeg", ".mpg", ".mts", ".ogv", ".ts",
    ".webm", ".wmv",
}

CATEGORIES = ("Scenes", "Images", "Galleries", "Performers", "Studios", "Tags", "Saved Filters")

# The filter type each find query takes its criteria as, by the query's name.
FILTER_TYPES = {
    "findScenes": "SceneFilterType",
    "findImages": "ImageFilterType",
    "findGalleries": "GalleryFilterType",
    "findPerformers": "PerformerFilterType",
    "findStudios": "StudioFilterType",
    "findTags": "TagFilterType",
    "findGroups": "GroupFilterType",
}

# For each category of folders: the query that lists them, the field of its answer that holds them, what is asked of
# each, and the filter that picks the files of one.
GROUPS = {
    "Galleries": ("findGalleries", "galleries", "id title folder { path } files { path }", "galleries"),
    "Performers": ("findPerformers", "performers", "id name", "performers"),
    "Studios": ("findStudios", "studios", "id name", "studios"),
    "Tags": ("findTags", "tags", "id name", "tags"),
}

SCENE_FIELDS = "id title rating100 tags { id name } performers { id name } files { path size mod_time fingerprints { type value } }"
IMAGE_FIELDS = """id title rating100 tags { id name } performers { id name } visual_files {
    ... on ImageFile { path size mod_time fingerprints { type value } }
    ... on VideoFile { path size mod_time fingerprints { type value } }
}"""

FILE_NAME = re.compile(r"\[([si])(\d+)\](\.[^.\[\]]*)?$")
FOLDER_NAME = re.compile(r"\[(\d+)\]$")


class SameServerRedirects(urllib.request.HTTPRedirectHandler):
    """Follows redirects without giving the API key to another server."""

    def redirect_request(self, request, *args):
        redirected = super().redirect_request(request, *args)
        if redirected is not None:
            here = urllib.parse.urlsplit(request.full_url)[:2]
            if urllib.parse.urlsplit(redirected.full_url)[:2] != here:
                redirected.remove_header("Apikey")
        return redirected


class Server:
    """The Stash server the settings name."""

    def __init__(self, config):
        self.base = str(config.get("url") or "").strip().rstrip("/")
        if self.base.endswith("/graphql"):
            self.base = self.base[: -len("/graphql")]
        variable = str(config.get("api_key_env") or "")
        self.key = str(config.get("api_key") or "").strip() or os.environ.get(variable, "")
        self.timeout = int(config.get("timeout_seconds") or 30)
        self.opener = urllib.request.build_opener(SameServerRedirects)

    def request(self, url, data=None, headers=None):
        """The response to a request, with failures raised as the errors rsimgv understands."""
        if urllib.parse.urlsplit(url).scheme not in ("http", "https"):
            raise OSError("The Stash server address must start with http:// or https://")
        headers = dict(headers or {})
        if self.key:
            headers["ApiKey"] = self.key
        try:
            return self.opener.open(urllib.request.Request(url, data=data, headers=headers), timeout=self.timeout)
        except urllib.error.HTTPError as err:
            err.close()
            if err.code in (401, 403):
                raise PermissionError("Stash refused the request; check the API key") from None
            if err.code == 404:
                raise FileNotFoundError("Stash has no such file") from None
            raise OSError(f"Stash answered {err.code} {err.reason}") from None
        except urllib.error.URLError as err:
            raise OSError(f"Cannot reach Stash at {self.base}: {err.reason}") from None

    def query(self, query, variables, partial=False):
        """The data a query answers with. With ``partial``, an answer that has some errors is still taken, and the
        errors are given with it as ``(data, messages)``."""
        body = json.dumps({"query": query, "variables": variables}).encode()
        headers = {"Content-Type": "application/json", "Accept": "application/json"}
        with self.request(f"{self.base}/graphql", body, headers) as response:
            try:
                answer = json.load(response)
            except ValueError:
                raise OSError("The server did not answer as Stash does; check its address") from None
        errors = [error.get("message", "error") for error in answer.get("errors") or []]
        if partial and answer.get("data"):
            return answer["data"], errors
        if errors:
            raise OSError("Stash: " + "; ".join(errors))
        return (answer["data"], errors) if partial else answer["data"]

    def media_url(self, kind, number):
        """Where the file of a scene (``s``) or an image (``i``) is read from."""
        path = f"scene/{number}/stream" if kind == "s" else f"image/{number}/image"
        return f"{self.base}/{path}"

    def shared_url(self, kind, number):
        """The media address with the key in it, for a program that cannot be given a header."""
        url = self.media_url(kind, number)
        return f"{url}?{urllib.parse.urlencode({'apikey': self.key})}" if self.key else url


class HttpFile:
    """A file on the server, read in ranges as it is wanted."""

    def __init__(self, server, url, size):
        self.server = server
        self.url = url
        self.size = size
        self.position = 0
        self.response = None

    def read(self, size=-1):
        wanted = self.size - self.position if size is None or size < 0 else min(size, self.size - self.position)
        chunks = []
        while wanted > 0:
            if self.response is None:
                self.response = self.start()
            chunk = self.response.read(wanted)
            if not chunk:
                self.drop()
                raise OSError("Stash ended the file early")
            chunks.append(chunk)
            self.position += len(chunk)
            wanted -= len(chunk)
        return b"".join(chunks)

    def start(self):
        """A response that carries the file from the current position on."""
        response = self.server.request(self.url, headers={"Range": f"bytes={self.position}-"})
        # A server that ignores the range sends the whole file, so what comes before the position is passed over.
        if response.status != 206:
            remaining = self.position
            while remaining > 0:
                passed = response.read(min(remaining, SKIP_AHEAD))
                if not passed:
                    response.close()
                    raise OSError("Stash ended the file early")
                remaining -= len(passed)
        return response

    def seek(self, offset, whence=io.SEEK_SET):
        base = {io.SEEK_SET: 0, io.SEEK_CUR: self.position, io.SEEK_END: self.size}[whence]
        target = base + offset
        if target < 0:
            raise ValueError("negative seek position")
        ahead = target - self.position
        if self.response is not None and 0 < ahead <= SKIP_AHEAD and target <= self.size:
            self.read(ahead)
        elif ahead != 0:
            self.drop()
            self.position = target
        return self.position

    def tell(self):
        return self.position

    def drop(self):
        if self.response is not None:
            self.response.close()
            self.response = None

    def close(self):
        self.drop()


def clean(text):
    """``text`` as part of a file name: no slashes or control characters, not hidden, and not too long."""
    text = "".join(" " if ord(c) < 32 or ord(c) == 127 else c for c in str(text or ""))
    return text.replace("/", "∕").strip().lstrip(".")[:120].strip()


def basename(path):
    return str(path or "").replace("\\", "/").rstrip("/").rpartition("/")[2]


def timestamp(text):
    try:
        return datetime.fromisoformat(text.replace("Z", "+00:00")).timestamp()
    except (AttributeError, ValueError):
        return None


def oshash(path, size):
    """The oshash of the file at ``path``, which is ``size`` bytes long. ``None`` for a file too short to have one, or
    one that cannot be read in full."""
    with open(path, "rb") as file:
        return stash_sync.oshash_of(file, size)


def given_title(item, extension=""):
    """The title the server gives an item, as one line for showing, or None where it gives none. A title is often
    the file's own name, whose extension would otherwise appear twice."""
    title = clean(item.get("title"))
    if title and extension and title.lower().endswith(extension.lower()):
        title = title[: -len(extension)].rstrip()
    return title or None


def file_entry(kind, item):
    """The dictionary for a scene or an image, or None for one with no file."""
    files = item.get("files" if kind == "s" else "visual_files") or []
    file = next((file for file in files if file.get("path")), None)
    if file is None:
        return None
    stem, extension = os.path.splitext(basename(file["path"]))
    title = given_title(item, extension)
    fingerprints = file.get("fingerprints") or []
    return {
        "name": f"{title or clean(stem) or ('Scene' if kind == 's' else 'Image')} [{kind}{item['id']}]{extension.lower()}",
        "title": title,
        "size": int(file.get("size") or 0),
        "modified": timestamp(file.get("mod_time")),
        # Where the server keeps the file, and its hash, to find the same file on this computer.
        "path": file["path"],
        "oshash": next((found.get("value") for found in fingerprints if found.get("type") == "oshash"), None),
        "tags": [tag["name"] for tag in item.get("tags") or [] if tag.get("name")],
        "performers": [p["name"] for p in item.get("performers") or [] if p.get("name")],
        "rating": item.get("rating100"),
    }


def folder_entry(category, item):
    if category == "Galleries":
        folder = (item.get("folder") or {}).get("path")
        files = item.get("files") or []
        fallback = basename(folder or (files[0].get("path") if files else ""))
        title = clean(item.get("title")) or clean(fallback) or "Gallery"
    else:
        title = clean(item.get("name")) or category[:-1]
    return {"name": f"{title} [{item['id']}]", "is_dir": True}


def parts_of(uri):
    """The names that lead from the root to ``uri``."""
    if not uri.startswith(SCHEME_ROOT):
        raise FileNotFoundError(uri)
    return [urllib.parse.unquote(part) for part in uri[len(SCHEME_ROOT):].split("/") if part]


def classify(uri):
    """What ``uri`` names: ``("dir", names)``, or ``("file", (kind, id))``."""
    parts = parts_of(uri)
    if not parts:
        return "dir", parts
    category = parts[0]
    if category not in CATEGORIES:
        raise FileNotFoundError(uri)
    grouped = category in GROUPS or category == "Saved Filters"
    if len(parts) == 1 or (grouped and len(parts) == 2 and FOLDER_NAME.search(parts[1])):
        return "dir", parts
    # A performer, studio, tag, gallery or group folder inside a saved filter of its kind.
    if category == "Saved Filters" and len(parts) == 3 and FOLDER_NAME.search(parts[2]) and not FILE_NAME.search(parts[2]):
        return "dir", parts
    found = FILE_NAME.search(parts[-1])
    if found and len(parts) == (3 if grouped else 2):
        return "file", (found[1], found[2])
    raise FileNotFoundError(uri)


class StashFilesystem:
    """Serves the ``stash`` scheme. rsimgv calls one method at a time."""

    def __init__(self, server):
        self.server = server
        # What Stash last said of each file, by kind and id, with when it said it.
        self.files = {}
        self.lock = threading.Lock()
        # The query that asks everything of a scene or an image, by kind, made from the server's schema when first wanted.
        self.detail_queries = {}
        # The hash of each local file looked at, by path, with the size and modification time it was worked out at.
        self.hashes = {}
        # What was looked up of each scene and image for a file elsewhere, by kind and id, with when.
        self.enriched = {}
        # Places a file elsewhere was looked up at and the server was not found to have, by address, with when, so
        # asking after every file in a folder does not ask the server again for each one it does not have.
        self.misses = {}
        # The cover image of each scene, by kind and id, with when it was fetched. Its bytes may be None, where
        # the scene has none.
        self.covers = {}
        # The picture the server gives for a scene with no cover, fetched once.
        self.default_cover = None
        # The hash of the cover image last sent to each scene, so sending the same one again is skipped.
        self.pushed_covers = {}
        # The sync that matches a file on this computer to its scene, set by the plugin once it is made.
        self.sync = None
        # The saved filters the server holds, by id, with when they were asked for.
        self.saved_filters = {}
        self.saved_filters_at = 0.0

    def remember(self, kind, number, entry):
        with self.lock:
            if len(self.files) >= MAX_REMEMBERED:
                self.files.clear()
            self.files[kind, str(number)] = (time.monotonic(), entry)

    def refresh(self, kind, number, uris=()):
        """Asks the server afresh what it says of the scene or image ``kind``/``number`` -- what ``stat``
        shows and what ``enrich`` gives -- keeps both answers where ``stat`` and ``enrich`` will find them in
        place of what was remembered, and returns them. Raises when the server cannot be asked or has no such
        item. The old answers stay in place when asking fails."""
        if kind == "s":
            operation = "findScene"
            fields = SCENE_FIELDS + " play_count play_duration play_history"
        else:
            operation = "findImage"
            fields = IMAGE_FIELDS
        item = self.server.query(f"query($id: ID) {{ {operation}(id: $id) {{ {fields} }} }}", {"id": number})[operation]
        entry = file_entry(kind, item) if item else None
        if entry is None:
            raise FileNotFoundError(f"Stash has no file for {kind}{number}")
        found = self.enrich_found(kind, item)
        with self.lock:
            if len(self.files) >= MAX_REMEMBERED:
                self.files.clear()
            self.files[(kind, str(number))] = (time.monotonic(), entry)
            if len(self.enriched) >= MAX_REMEMBERED:
                self.enriched.clear()
            self.enriched[(kind, str(number))] = (time.monotonic(), found)
            for uri in uris:
                if uri:
                    self.misses.pop(uri, None)
        if self.sync is not None:
            for uri in uris:
                if uri:
                    self.sync.forget(uri)
        return entry, dict(found)

    def pages(self, operation, field, fields, filter_name=None, criteria=None, find_filter=None):
        """Every item a find query gives, asked for a page at a time. ``find_filter`` is a saved filter's, whose
        search and sorting are kept and whose paging is replaced by this one's."""
        arguments, passed, variables = "$filter: FindFilterType", "filter: $filter", {}
        if criteria is not None:
            arguments += f", $criteria: {FILTER_TYPES[operation]}"
            passed += f", {filter_name}: $criteria"
            variables["criteria"] = criteria
        query = f"query({arguments}) {{ {operation}({passed}) {{ count {field} {{ {fields} }} }} }}"
        extra = {}
        if find_filter:
            for key in ("q", "sort", "direction"):
                if find_filter.get(key):
                    extra[key] = find_filter[key]
        page, seen = 1, 0
        while True:
            variables["filter"] = {"page": page, "per_page": PAGE, "sort": "id", "direction": "ASC", **extra}
            found = self.server.query(query, variables)[operation]
            items = found[field]
            yield from items
            seen += len(items)
            if not items or seen >= found["count"]:
                return
            page += 1

    def media(self, kind, criteria=None, find_filter=None):
        """The entries of the scenes (``s``) or images (``i``) that meet ``criteria``."""
        if kind == "s":
            items = self.pages("findScenes", "scenes", SCENE_FIELDS, "scene_filter", criteria, find_filter)
        else:
            items = self.pages("findImages", "images", IMAGE_FIELDS, "image_filter", criteria, find_filter)
        for item in items:
            entry = file_entry(kind, item)
            if entry is not None:
                self.remember(kind, item["id"], entry)
                yield entry

    def list(self, uri):
        what, parts = classify(uri)
        if what != "dir":
            raise NotADirectoryError(uri)
        if not parts:
            for category in CATEGORIES:
                yield {"name": category, "is_dir": True}
        elif parts == ["Scenes"]:
            yield from self.media("s")
        elif parts == ["Images"]:
            yield from self.media("i")
        elif parts == ["Saved Filters"]:
            for saved in self.all_saved_filters():
                yield {"name": f"{clean(saved.get('name')) or 'Saved filter'} [{saved['id']}]", "is_dir": True}
        elif parts[0] == "Saved Filters":
            if len(parts) == 3:
                yield from self.filter_entity_items(parts[1], parts[2])
            else:
                yield from self.filter_items(parts[1])
        elif len(parts) == 1:
            operation, field, fields, _ = GROUPS[parts[0]]
            for item in self.pages(operation, field, fields):
                yield folder_entry(parts[0], item)
        else:
            category = parts[0]
            criterion = {"value": [FOLDER_NAME.search(parts[1])[1]], "modifier": "INCLUDES"}
            # Studios and tags form trees. Only what is under the one chosen itself is listed.
            if category in ("Studios", "Tags"):
                criterion["depth"] = 0
            criteria = {GROUPS[category][3]: criterion}
            if category != "Galleries":
                yield from self.media("s", criteria)
            yield from self.media("i", criteria)

    def all_saved_filters(self):
        """Every saved filter on the server. Asked again only once what was heard of them goes stale."""
        with self.lock:
            fresh = self.saved_filters and time.monotonic() - self.saved_filters_at < FRESH_SECONDS
            known = list(self.saved_filters.values()) if fresh else None
        if known is not None:
            return known
        found = self.server.query(
            "query { findSavedFilters { id mode name find_filter { q sort direction } object_filter } }", {})["findSavedFilters"]
        with self.lock:
            self.saved_filters = {str(saved["id"]): saved for saved in found}
            self.saved_filters_at = time.monotonic()
        return found

    def filter_items(self, folder):
        """What the saved filter named by ``folder`` finds: its scenes or images, or the folders of the
        performers, studios, tags, galleries or groups it finds. A filter of scene markers or movies finds
        nothing here, as there is nothing of those to show as files."""
        number = FOLDER_NAME.search(folder)[1]
        saved = {str(item["id"]): item for item in self.all_saved_filters()}.get(str(number))
        if saved is None:
            raise FileNotFoundError(folder)
        mode = str(saved.get("mode") or "").upper()
        criteria = saved.get("object_filter") or None
        find_filter = saved.get("find_filter")
        if mode == "SCENES":
            yield from self.media("s", criteria, find_filter)
        elif mode == "IMAGES":
            yield from self.media("i", criteria, find_filter)
        elif mode in ("PERFORMERS", "STUDIOS", "TAGS", "GALLERIES"):
            category = {"PERFORMERS": "Performers", "STUDIOS": "Studios", "TAGS": "Tags", "GALLERIES": "Galleries"}[mode]
            operation, field, fields, filter_name = GROUPS[category]
            for item in self.pages(operation, field, fields, filter_name, criteria, find_filter):
                yield folder_entry(category, item)
        elif mode == "GROUPS":
            for item in self.pages("findGroups", "groups", "id name", "group_filter", criteria, find_filter):
                yield folder_entry("Groups", item)

    def filter_entity_items(self, folder, entity_folder):
        """The scenes and images of one performer, studio, tag, gallery or group a saved filter found, as
        browsing into that folder of its kind lists them."""
        number = FOLDER_NAME.search(folder)[1]
        saved = {str(item["id"]): item for item in self.all_saved_filters()}.get(str(number))
        if saved is None:
            raise FileNotFoundError(folder)
        mode = str(saved.get("mode") or "").upper()
        filter_names = {"PERFORMERS": "performers", "STUDIOS": "studios", "TAGS": "tags",
                        "GALLERIES": "galleries", "GROUPS": "groups"}
        if mode not in filter_names:
            return
        criterion = {"value": [FOLDER_NAME.search(entity_folder)[1]], "modifier": "INCLUDES"}
        if mode in ("STUDIOS", "TAGS"):
            criterion["depth"] = 0
        criteria = {filter_names[mode]: criterion}
        if mode != "GALLERIES":
            yield from self.media("s", criteria)
        yield from self.media("i", criteria)

    def _query_entry(self, kind, number):
        """Asks the server what it says of a file, as ``entry`` gives it, without keeping the answer."""
        operation, fields = ("findScene", SCENE_FIELDS) if kind == "s" else ("findImage", IMAGE_FIELDS)
        item = self.server.query(f"query($id: ID) {{ {operation}(id: $id) {{ {fields} }} }}", {"id": number})[operation]
        entry = file_entry(kind, item) if item else None
        if entry is None:
            raise FileNotFoundError(f"Stash has no file for {kind}{number}")
        return entry

    def entry(self, kind, number, any_age=False):
        """What Stash says of a file. With ``any_age``, whatever it said before will do, however long ago."""
        with self.lock:
            known = self.files.get((kind, number))
        if known and (any_age or time.monotonic() - known[0] < FRESH_SECONDS):
            return known[1]
        entry = self._query_entry(kind, number)
        self.remember(kind, number, entry)
        return entry

    def on_this_computer(self, entry):
        """The path of a local file that is the file ``entry`` describes, or None. It has to be at the path the server
        gives, and have the same size and oshash, so a different file that happens to be there is never taken."""
        path, expected = entry.get("path"), entry.get("oshash")
        if not path or not expected or not os.path.isabs(path):
            return None
        try:
            # Only an ordinary file is opened: reading a pipe or a device could wait for ever.
            if not os.path.isfile(path):
                return None
            found = os.stat(path)
            if found.st_size != entry["size"]:
                return None
            version = (found.st_size, found.st_mtime_ns)
            with self.lock:
                known = self.hashes.get(path)
            if known is None or known[0] != version:
                known = (version, oshash(path, found.st_size))
                with self.lock:
                    self.hashes[path] = known
            return path if known[1] is not None and known[1] == int(expected, 16) else None
        except (OSError, ValueError):
            return None

    def stat(self, uri):
        what, found = classify(uri)
        if what == "dir":
            # rsimgv knows the folder's name from its location.
            return {"is_dir": True}
        # The name asked for is kept, even if the title has changed since.
        entry = dict(self.entry(*found))
        del entry["name"]
        return entry

    def open(self, uri):
        what, found = classify(uri)
        if what == "dir":
            raise IsADirectoryError(uri)
        kind, number = found
        entry = self.entry(kind, number)
        local = self.on_this_computer(entry)
        if local:
            return open(local, "rb")
        size = entry["size"]
        url = self.server.media_url(kind, number)
        if kind == "i" and size <= IN_MEMORY:
            with self.server.request(url) as response:
                return io.BytesIO(response.read())
        return HttpFile(self.server, url, size)

    def properties(self, uri):
        """Everything the server says of a file, in titled groups of names and values."""
        what, found = classify(uri)
        if what != "file":
            return []
        kind, number = found
        type_name, operation = ("Scene", "findScene") if kind == "s" else ("Image", "findImage")
        if kind not in self.detail_queries:
            self.detail_queries[kind] = stash_details.item_query(self.server.query, type_name, operation)
        data, errors = self.server.query(self.detail_queries[kind], {"id": number}, partial=True)
        item = data.get(operation)
        if not item:
            if errors:
                raise OSError("Stash: " + "; ".join(errors))
            raise FileNotFoundError(f"Stash has no {type_name.lower()} {number}")
        groups = stash_details.describe_item(type_name, item, self.server.key)
        if errors:
            groups.append(("Stash could not give everything", [("Error", error) for error in errors]))
        return groups

    def missed(self, uri):
        """Whether the server was recently not found to have the file at ``uri``."""
        with self.lock:
            when = self.misses.get(uri)
        return when is not None and time.monotonic() - when < FRESH_SECONDS

    def miss(self, uri):
        """Notes that the server was not found to have the file at ``uri``, so it is not asked again for a while."""
        with self.lock:
            if len(self.misses) >= MAX_REMEMBERED:
                self.misses.clear()
            self.misses[uri] = time.monotonic()

    def _query_enriched(self, kind, number):
        """Asks the server what it says of the scene or image, as ``enrich`` gives it, without keeping the
        answer. None when the server has no such item. Raises what asking raises."""
        if kind == "s":
            operation = "findScene"
            fields = ("id title rating100 play_count play_duration play_history tags { id name } "
                      "performers { id name } files { path }")
        else:
            operation = "findImage"
            fields = "id title rating100 tags { id name } performers { id name } visual_files { ... on ImageFile { path } ... on VideoFile { path } }"
        item = self.server.query(f"query($id: ID) {{ {operation}(id: $id) {{ {fields} }} }}", {"id": number})[operation]
        if item is None:
            return None
        history = item.get("play_history") or []
        files = item.get("files" if kind == "s" else "visual_files") or []
        extension = os.path.splitext(basename(files[0].get("path")))[1] if files else ""
        return {
            "title": given_title(item, extension),
            "tags": [tag["name"] for tag in item.get("tags") or [] if tag.get("name")],
            "performers": [p["name"] for p in item.get("performers") or [] if p.get("name")],
            "rating": item.get("rating100"),
            "views": item.get("play_count") or len(history),
            "watched_seconds": float(item.get("play_duration") or 0),
        }

    def enrich(self, uri):
        """What the server knows of the file at ``uri``, wherever it is: its title, tags, performers, rating, plays
        and time watched, as a dictionary, or None if the server has no scene or image that is this file. A file on
        this computer is matched to its scene by its oshash, as syncing matches it. Asked for the items shown, so
        what was found — and what was not, where the server cannot be reached either — is believed for a while."""
        if self.missed(uri):
            return None
        named = scene_of(uri)
        if named is not None:
            kind, number = named
        elif self.sync is not None:
            try:
                scene_id = self.sync.find_scene(uri)
            except Exception:
                self.miss(uri)
                return None
            if scene_id is None:
                self.miss(uri)
                return None
            kind, number = "s", scene_id
        else:
            return None
        key = (kind, str(number))
        with self.lock:
            known = self.enriched.get(key)
        if known and time.monotonic() - known[0] < FRESH_SECONDS:
            return dict(known[1])
        try:
            found = self._query_enriched(kind, number)
        except Exception:
            self.miss(uri)
            return None
        if found is None:
            self.miss(uri)
            return None
        with self.lock:
            if len(self.enriched) >= MAX_REMEMBERED:
                self.enriched.clear()
            self.enriched[key] = (time.monotonic(), found)
        return dict(found)

    @staticmethod
    def enrich_found(kind, item):
        """What the server says of a scene or image, as `enrich` gives it, from the fields its queries ask for."""
        history = item.get("play_history") or []
        files = item.get("files" if kind == "s" else "visual_files") or []
        extension = os.path.splitext(basename(files[0].get("path")))[1] if files else ""
        return {
            "title": given_title(item, extension),
            "tags": [tag["name"] for tag in item.get("tags") or [] if tag.get("name")],
            "performers": [p["name"] for p in item.get("performers") or [] if p.get("name")],
            "rating": item.get("rating100"),
            "views": item.get("play_count") or len(history),
            "watched_seconds": float(item.get("play_duration") or 0),
        }

    def remember_enriched(self, kind, number, found):
        """Notes what the server says of a scene or image, by kind and id, as `enrich` remembers it."""
        with self.lock:
            if len(self.enriched) >= MAX_REMEMBERED:
                self.enriched.clear()
            self.enriched[(kind, str(number))] = (time.monotonic(), found)

    def enrich_many(self, uris):
        """What the server knows of each file at the given addresses, as a dictionary by address, asked for
        together: one GraphQL request with a field aliased for each scene or image named its address gives,
        and one aliased for each oshash of a file on this computer, so a folder of files is a round trip
        rather than one per file. A file several scenes share a hash with, or none has the hash of, falls
        back to the one-at-a-time matching syncing uses. Addresses the server was recently not found to
        have are answered from that note without asking."""
        results = {}
        named, local = [], []
        for uri in dict.fromkeys(uris):
            if self.missed(uri):
                results[uri] = None
                continue
            found = scene_of(uri)
            if found is not None:
                named.append((uri, found[0], found[1]))
            elif self.sync is not None:
                local.append(uri)
            else:
                results[uri] = None
        # The oshash and size of each local file, and what syncing already matched it to, where it did.
        hashed, settled = [], {}
        for uri in local:
            try:
                if uri.startswith("/"):
                    stat = os.stat(uri)
                    size, stamp = stat.st_size, stat.st_mtime_ns
                else:
                    stat = rsimgv.vfs.stat(uri)
                    size, stamp = stat.get("size") or 0, stat.get("modified")
            except Exception:
                self.miss(uri)
                results[uri] = None
                continue
            with self.sync.lock:
                known = (uri, size, stamp) in self.sync.known
                scene_id = self.sync.known.get((uri, size, stamp))
            if known:
                settled[uri] = scene_id
                continue
            try:
                with self.sync.open_file(uri) as file:
                    found = stash_sync.oshash_of(file, size)
            except Exception:
                found = None
            hashed.append((uri, size, stamp, found))
        scene_fields = ("id title rating100 play_count play_duration play_history tags { id name } "
                        "performers { id name } files { path size fingerprints { type value } }")
        image_fields = ("id title rating100 tags { id name } performers { id name } "
                        "visual_files { ... on ImageFile { path } ... on VideoFile { path } }")
        parts = []
        for index, (uri, kind, number) in enumerate(named):
            operation = "findScene" if kind == "s" else "findImage"
            fields = scene_fields if kind == "s" else image_fields
            parts.append(f"n{index}: {operation}(id: {int(number)}) {{ {fields} }}")
        for index, (uri, size, stamp, found) in enumerate(hashed):
            if found is None:
                continue
            parts.append(
                f'o{index}: findScenes(filter: {{per_page: 25}}, scene_filter: {{oshash: {{value: "{found:016x}", modifier: EQUALS}}}}) '
                f"{{ scenes {{ {scene_fields} }} }}")
        items = {}
        if parts:
            try:
                data = self.server.query("query { " + " ".join(parts) + " }", {})
            except Exception:
                # The batched request as a whole failed: each file on its own, as `enrich` asks.
                return {uri: self._enrich_one(uri) for uri in uris}
            for index, (uri, kind, number) in enumerate(named):
                item = data.get(f"n{index}")
                if item is not None:
                    items[uri] = (kind, item)
            fallback = {}
            for index, (uri, size, stamp, found) in enumerate(hashed):
                candidates = ((data.get(f"o{index}") or {}).get("scenes") or []) if found is not None else []
                scene_id = None
                if len(candidates) == 1:
                    items[uri] = ("s", candidates[0])
                    scene_id = candidates[0]["id"]
                elif len(candidates) > 1:
                    try:
                        with self.sync.open_file(uri) as file:
                            narrowed = self.sync.narrow(uri, file, candidates)
                    except Exception:
                        narrowed = []
                    if len(narrowed) == 1:
                        items[uri] = ("s", narrowed[0])
                        scene_id = narrowed[0]["id"]
                if scene_id is None and not candidates and uri.startswith("/"):
                    # No scene has the hash: the scene whose file is at this path and size, as syncing takes it.
                    by_path = [scene for scene in self.sync.scenes({"path": {"value": uri, "modifier": "EQUALS"}})
                               if any(held.get("size") == size for held in scene["files"])]
                    if len(by_path) == 1:
                        fallback[uri] = str(by_path[0]["id"])
                        continue
                if uri not in items and uri not in fallback:
                    settled[uri] = None
                elif scene_id is not None:
                    settled[uri] = scene_id
            for uri, scene_id in settled.items():
                if scene_id is not None and uri not in items and uri not in fallback:
                    fallback[uri] = str(scene_id)
            if fallback:
                query = "query { " + " ".join(
                    f'f{index}: findScene(id: {int(number)}) {{ {scene_fields} }}'
                    for index, number in enumerate(fallback.values())) + " }"
                try:
                    fetched = self.server.query(query, {})
                    for index, uri in enumerate(fallback):
                        item = fetched.get(f"f{index}")
                        if item is not None:
                            items[uri] = ("s", item)
                            settled[uri] = fallback[uri]
                except Exception:
                    fallback = {}
            for uri, size, stamp, found in hashed:
                with self.sync.lock:
                    if len(self.sync.known) >= stash_sync.MAX_KNOWN:
                        self.sync.known.clear()
                    self.sync.known[(uri, size, stamp)] = settled.get(uri)
        for uri, scene_id in settled.items():
            if scene_id is not None and uri not in items:
                fallback_needed = scene_id
                try:
                    item = self.server.query(
                        f"query($id: ID) {{ findScene(id: $id) {{ {scene_fields} }} }}", {"id": scene_id})["findScene"]
                except Exception:
                    item = None
                if item is not None:
                    items[uri] = ("s", item)
        for uri, (kind, item) in items.items():
            found = self.enrich_found(kind, item)
            results[uri] = found
            self.remember_enriched(kind, item["id"], found)
        for uri in dict.fromkeys(uris):
            if uri not in results:
                self.miss(uri)
                results[uri] = None
        return results

    def _enrich_one(self, uri):
        """`enrich` for one address, where it fails giving nothing."""
        try:
            return self.enrich(uri)
        except Exception:
            return None

    def names_of(self, uri, field):
        """The names of the ``field`` (tags or performers) of the scene or image at ``uri``."""
        what, found = classify(uri)
        if what != "file":
            return []
        kind, number = found
        operation = "findScene" if kind == "s" else "findImage"
        item = self.server.query(f"query($id: ID) {{ {operation}(id: $id) {{ {field} {{ id name }} }} }}", {"id": number})[operation]
        return [named["name"] for named in (item or {}).get(field) or [] if named.get("name")]

    def tags(self, uri):
        """The names of the tags of the scene or image at ``uri``."""
        return self.names_of(uri, "tags")

    def performers(self, uri):
        """The names of the performers of the scene or image at ``uri``."""
        return self.names_of(uri, "performers")

    def available_named(self, operation, field):
        """The name of everything a find query gives, in the order a reader would look for one."""
        names = [item["name"] for item in self.pages(operation, field, "id name")]
        return sorted(names, key=lambda name: (name.casefold(), name))

    def available_tags(self, uri):
        """The name of every tag on the server, in the order a reader would look for one."""
        return self.available_named("findTags", "tags")

    def available_performers(self, uri):
        """The name of every performer on the server, in the order a reader would look for one."""
        return self.available_named("findPerformers", "performers")

    def resolve_named(self, uri):
        """``(kind, id)`` of the scene or image at ``uri``: the one a ``stash:///`` address names, or the
        scene a file on this computer is matched to by its oshash."""
        named = scene_of(uri)
        if named is not None:
            return named
        if self.sync is not None:
            try:
                scene_id = self.sync.find_scene(uri)
            except Exception:
                scene_id = None
            if scene_id is not None:
                return "s", scene_id
        raise FileNotFoundError(uri)

    def set_named(self, uri, names, list_operation, list_field, create_mutation, create_input, link_field):
        """Gives the scene or image at ``uri`` exactly the ``link_field`` (tags or performers) named:
        names the server has none of yet are made there, and only those added and taken away are changed.
        What was remembered of the file is forgotten, and its folder is told it changed."""
        kind, number = self.resolve_named(uri)
        wanted, seen = [], set()
        for name in names:
            name = str(name).strip()
            if name and name.casefold() not in seen:
                seen.add(name.casefold())
                wanted.append(name)
        by_name = {}
        for item in self.pages(list_operation, list_field, "id name"):
            by_name.setdefault(item["name"].casefold(), str(item["id"]))
        wanted_ids = []
        for name in wanted:
            named_id = by_name.get(name.casefold())
            if named_id is None:
                created = self.server.query(
                    f"mutation($input: {create_input}!) {{ {create_mutation}(input: $input) {{ id }} }}",
                    {"input": {"name": name}})[create_mutation]
                named_id = str(created["id"])
                by_name[name.casefold()] = named_id
            wanted_ids.append(named_id)
        operation = "findScene" if kind == "s" else "findImage"
        item = self.server.query(f"query($id: ID) {{ {operation}(id: $id) {{ {link_field} {{ id }} }} }}", {"id": number})[operation]
        if item is None:
            raise FileNotFoundError(uri)
        held = {str(named["id"]) for named in item.get(link_field) or []}
        mutation = "bulkSceneUpdate" if kind == "s" else "bulkImageUpdate"
        ids_key = f"{link_field[:-1]}_ids"
        for mode, ids in (("ADD", [named_id for named_id in wanted_ids if named_id not in held]),
                          ("REMOVE", sorted(held - set(wanted_ids)))):
            if ids:
                self.server.query(
                    f"mutation($input: Bulk{'Scene' if kind == 's' else 'Image'}UpdateInput!) {{ {mutation}(input: $input) {{ id }} }}",
                    {"input": {"ids": [number], ids_key: {"ids": ids, "mode": mode}}})
        with self.lock:
            self.files.pop((kind, str(number)), None)
            self.enriched.pop((kind, str(number)), None)
        rsimgv.vfs.notify(uri, "changed")

    def set_tags(self, uri, tags):
        """Gives the scene or image at ``uri`` exactly ``tags``. See `set_named`."""
        self.set_named(uri, tags, "findTags", "tags", "tagCreate", "TagCreateInput", "tags")

    def set_performers(self, uri, performers):
        """Gives the scene or image at ``uri`` exactly ``performers``. See `set_named`."""
        self.set_named(uri, performers, "findPerformers", "performers", "performerCreate", "PerformerCreateInput", "performers")

    # The properties of a scene or image that can be changed on the server, in the order they are shown: each
    # entry is the key the server knows it by, its label, whether it takes several lines, and whether it is a
    # choice of on or off. Rating is left out, as what rsimgv holds of it is the truth and syncing sends it.
    EDITABLE = {
        "s": [("title", "Title", False, False), ("code", "Code", False, False), ("details", "Details", True, False),
              ("director", "Director", False, False), ("date", "Date", False, False),
              ("urls", "URLs", True, False), ("organized", "Organized", False, True)],
        "i": [("title", "Title", False, False), ("code", "Code", False, False), ("details", "Details", True, False),
              ("photographer", "Photographer", False, False), ("date", "Date", False, False),
              ("urls", "URLs", True, False), ("organized", "Organized", False, True)],
    }

    def editable_properties(self, uri):
        """The properties of the scene or image at ``uri`` that can be changed on the server, with their values
        now, as dictionaries with a key, a label, a value and a kind: ``text``, ``multiline`` or ``bool``."""
        kind, number = self.resolve_named(uri)
        operation = "findScene" if kind == "s" else "findImage"
        fields = " ".join(key for key, _, _, _ in self.EDITABLE[kind])
        try:
            item = self.server.query(f"query($id: ID) {{ {operation}(id: $id) {{ id {fields} }} }}", {"id": number})[operation]
        except OSError:
            # A server too old for some field, such as ``urls``, is asked for the rest without it.
            fields = " ".join(key for key, _, _, _ in self.EDITABLE[kind] if key != "urls")
            item = self.server.query(f"query($id: ID) {{ {operation}(id: $id) {{ id {fields} }} }}", {"id": number})[operation]
        if item is None:
            raise FileNotFoundError(uri)
        shown = []
        for key, label, multiline, boolean in self.EDITABLE[kind]:
            if key not in item:
                continue
            held = item.get(key)
            if boolean:
                value, kind = bool(held), "bool"
            elif key == "urls":
                value, kind = "\n".join(held or []), "multiline"
            else:
                value, kind = "" if held is None else str(held), ("multiline" if multiline else "text")
            shown.append({"key": key, "label": label, "value": value, "kind": kind})
        return shown

    def set_properties(self, uri, properties):
        """Gives the scene or image at ``uri`` the given properties, a dictionary of keys to new values as text:
        only the properties named are changed. What was remembered of the item is forgotten, and its folder is
        told it changed."""
        kind, number = self.resolve_named(uri)
        update = {"id": number}
        for key, value in (properties or {}).items():
            if key not in {known for known, _, _, _ in self.EDITABLE[kind]}:
                continue
            if key == "date":
                update[key] = str(value).strip() or None
            elif key == "urls":
                update[key] = [line.strip() for line in str(value).splitlines() if line.strip()]
            elif key == "organized":
                update[key] = value in (True, "true", "True", "1")
            else:
                update[key] = "" if value is None else str(value)
        type_name = "Scene" if kind == "s" else "Image"
        mutation = f"{type_name.lower()}Update"
        self.server.query(f"mutation($input: {type_name}UpdateInput!) {{ {mutation}(input: $input) {{ id }} }}", {"input": update})
        with self.lock:
            self.files.pop((kind, str(number)), None)
            self.enriched.pop((kind, str(number)), None)
            self.misses.pop(uri, None)
        rsimgv.vfs.notify(uri, "changed")

    def scene_screenshot(self, number):
        """The bytes of a scene's screenshot address: its cover image where it has one, a picture generated for
        it before covers were held, and otherwise the server's own placeholder picture."""
        with self.server.request(f"{self.server.base}/scene/{number}/screenshot") as response:
            return response.read()

    def remote_cover(self, uri):
        """The cover image of the scene that is the file at ``uri``, as image bytes, or None where the scene has
        none. A file on this computer is matched to its scene by its oshash, as syncing matches it, and the
        server's placeholder for a scene with no cover is told apart from a cover by asking for it directly."""
        named = scene_of(uri)
        if named is not None:
            kind, number = named
        elif self.sync is not None:
            try:
                scene_id = self.sync.find_scene(uri)
            except Exception:
                return None
            if scene_id is None:
                return None
            kind, number = "s", scene_id
        else:
            return None
        if kind != "s":
            return None
        key = (kind, str(number))
        with self.lock:
            known = self.covers.get(key)
        if known and time.monotonic() - known[0] < FRESH_SECONDS:
            return known[1]
        try:
            data = self.scene_screenshot(number)
        except Exception:
            return None
        try:
            if self.default_cover is None:
                with self.server.request(f"{self.server.base}/scene/{number}/screenshot?default=true") as response:
                    self.default_cover = response.read()
            if data == self.default_cover:
                data = None
        except Exception:
            pass
        with self.lock:
            if len(self.covers) >= MAX_REMEMBERED:
                self.covers.clear()
            self.covers[key] = (time.monotonic(), data)
        return data

    def set_remote_cover(self, uri, data):
        """Makes ``data``, the encoded bytes of an image, the cover image of the scene that is the file at
        ``uri`` on the server, unless that scene already has it as its cover. What was remembered of the
        scene's cover is replaced by it, so it is shown at once."""
        kind, number = self.resolve_named(uri)
        if kind != "s":
            raise OSError("Only a scene has a cover image")
        digest = hashlib.sha256(bytes(data)).hexdigest()
        with self.lock:
            already = self.pushed_covers.get((kind, str(number))) == digest
        if already:
            return
        encoded = "data:image/jpeg;base64," + base64.b64encode(bytes(data)).decode()
        self.server.query(
            "mutation($input: SceneUpdateInput!) { sceneUpdate(input: $input) { id } }",
            {"input": {"id": number, "cover_image": encoded}})
        with self.lock:
            self.pushed_covers[(kind, str(number))] = digest
            self.covers[(kind, str(number))] = (time.monotonic(), bytes(data))

    def local_path(self, uri):
        """Where the player and ffmpeg read a file from: the same file on this computer if there is one, and otherwise
        a video's address, so it is streamed rather than copied whole first.

        The server is only asked about a file nothing has been heard of, such as one from a saved playlist: rsimgv may
        call this while the window waits, and does so only for files it has listed, which are remembered.
        """
        what, found = classify(uri)
        if what != "file":
            return None
        try:
            local = self.on_this_computer(self.entry(*found, any_age=True))
        except OSError:
            local = None
        if local:
            return local
        extension = os.path.splitext(parts_of(uri)[-1])[1].lower()
        if found[0] == "i" and extension not in VIDEO_EXTENSIONS:
            return None
        return self.server.shared_url(*found)


def read_config():
    path = os.path.join(os.path.dirname(rsimgv.host.config_path()), "config.json")
    config = {"url": "http://localhost:9999", "api_key_env": "STASH_API_KEY"}
    try:
        with open(path, encoding="utf-8") as file:
            config.update(json.load(file))
    except FileNotFoundError:
        pass
    return config


def scene_of(where):
    """``(kind, id)`` of the file a ``stash:///`` address names, or None for any other address."""
    if not where.startswith(SCHEME_ROOT):
        return None
    try:
        what, found = classify(where)
    except FileNotFoundError:
        return None
    return found if what == "file" else None


class Plugin:
    def __init__(self):
        self.filesystem = None
        self.sync = None
        self.ws = None
        # What the viewer shows now, as describe_media builds it, or None when it shows nothing.
        self.current = None

    def activate(self, host):
        config = read_config()
        self.filesystem = StashFilesystem(Server(config))
        self.sync = stash_sync.StashSync(self.filesystem.server, config, scene_of)
        self.filesystem.sync = self.sync
        self.sync.start()
        self.ws = stash_ws.StashWebSocketServer(config, self.filesystem.server.base, on_command=self.handle_ws_command)
        self.ws.set_current(self.current)
        if not self.ws.start() and self.ws.error:
            rsimgv.notify(f"Stash websocket: {self.ws.error}", level="warning")

    def invoke_action(self, action, context):
        if action == "export-all" and self.sync is not None:
            self.sync.export_all()
        elif action == "open-in-stash":
            self.open_in_stash(context)
        elif action == "refresh-in-stash":
            self.refresh_in_stash(context)
        elif action == "focus-stash":
            self.focus_stash(context)

    def deactivate(self):
        if self.ws is not None:
            self.ws.stop()
        self.ws = None
        self.current = None
        if self.sync is not None:
            self.sync.stop()
        self.sync = None
        self.filesystem = None

    def on_event(self, name, data):
        if self.sync is not None:
            self.sync.on_event(name, data)
        if name in ("viewer.opened", "viewer.item_changed"):
            self.current = self.describe_media(data.get("uri") or data.get("path"), data)
        elif name == "viewer.closed":
            self.current = None
        if self.ws is not None:
            self.ws.set_current(self.current)
            self.ws.notify_event(name, data)

    @staticmethod
    def describe_media(where, data=None):
        """What Stash needs to open its page for a file: its local path and its address, and -- for a file opened
        from Stash -- which scene or image it is, with the path of that item's page in Stash's web interface as a
        suggestion. ``None`` when there is no file to describe."""
        if not where:
            return None
        data = data or {}
        path = data.get("path")
        if path is None and where.startswith("/"):
            path = where
        uri = data.get("uri") or where
        named = scene_of(uri)
        kind, number, suggested = None, None, None
        if named is not None:
            kind = "scene" if named[0] == "s" else "image"
            number = str(named[1])
            suggested = f"/scenes/{number}" if kind == "scene" else f"/images/{number}"
        filename = ""
        if path:
            filename = os.path.basename(path)
        if not filename and uri:
            filename = urllib.parse.unquote(uri.rstrip("/").rsplit("/", 1)[-1])
        return {
            "path": path,
            "uri": uri,
            "kind": kind,
            "id": number,
            # Filled in when the media is actually sent somewhere (see fill_locator): knowing them costs file
            # IO or a server answer, and the viewer changes item far more often than anyone sends it.
            "oshash": None,
            "size": None,
            "filename": filename,
            "suggested_path": suggested,
        }

    def fill_locator(self, media):
        """Fills in what else identifies ``media`` -- its size and oshash, and the server's path for a Stash
        item when the same file is on this computer -- for an open_media command. Best effort: anything that
        cannot be read or is not known stays ``null``, and nothing here may fail the command."""
        try:
            path = media.get("path")
            if path and os.path.isfile(path):
                found = os.stat(path)
                media["size"] = found.st_size
                with open(path, "rb") as held:
                    oshash = stash_sync.oshash_of(held, found.st_size)
                if oshash is not None:
                    media["oshash"] = f"{oshash:016x}"
                return media
            if media.get("kind") and media.get("id") and self.filesystem is not None:
                letter = "s" if media["kind"] == "scene" else "i"
                with self.filesystem.lock:
                    known = self.filesystem.files.get((letter, str(media["id"])))
                entry = known[1] if known else None
                if entry:
                    if entry.get("oshash"):
                        media["oshash"] = str(entry["oshash"]).lower()
                    if entry.get("size"):
                        media["size"] = entry["size"]
                    server_path = entry.get("path")
                    if server_path and os.path.isfile(server_path):
                        media["path"] = server_path
        except Exception:
            pass
        return media

    def viewer_timestamp(self, context):
        """Where the viewer has got to in what it shows, for a video: the timestamp an open_media command
        carries so Stash opens at the same moment. ``None`` for a picture, for a merely selected item while
        browsing, and when the viewer is closed."""
        if context.get("selected") and not context.get("viewer"):
            return None
        try:
            position = rsimgv.host.call("view.info").get("position")
        except Exception:
            return None
        if isinstance(position, bool) or not isinstance(position, (int, float)):
            return None
        # Whole seconds: Stash is sent an integer timestamp.
        return int(position) if position >= 0 else None
    def current_media(self, context):
        """The media to send to Stash: what the viewer shows, else the item selected while browsing, else what
        view.info names, else what the viewer last showed (which the events keep)."""
        viewer = context.get("viewer") if isinstance(context, dict) else None
        if isinstance(viewer, dict) and (viewer.get("uri") or viewer.get("path")):
            return self.describe_media(viewer.get("uri") or viewer.get("path"), viewer)
        selected = context.get("selected") if isinstance(context, dict) else None
        if selected:
            folder, folder_uri = context.get("path"), context.get("uri")
            data = {}
            if folder:
                data["path"] = os.path.join(folder, selected)
            if folder_uri:
                data["uri"] = folder_uri.rstrip("/") + "/" + urllib.parse.quote(selected)
            return self.describe_media(data.get("uri") or data.get("path"), data)
        try:
            info = rsimgv.host.call("view.info")
        except Exception:
            info = {}
        name = info.get("filename") if isinstance(info, dict) else None
        directory = info.get("directory") if isinstance(info, dict) else None
        if name and directory:
            if str(directory).startswith("/"):
                where = os.path.join(str(directory), name)
                return self.describe_media(where, {"path": where})
            where = str(directory).rstrip("/") + "/" + str(name)
            return self.describe_media(where, {"uri": where})
        return self.current

    def outbound_playlist(self, media):
        """The queue an open_media command to Stash carries, when there is one to carry: the whole playlist
        when the media in the viewer is its current item, else the browse view's marked items when several
        are marked, else None. The opened media is the current index where it is among them. Runs on the
        main thread, as the host calls it makes do; locators are descriptions only (oshash/size filled for
        a short queue, left null beyond that rather than reading the ends of hundreds of files)."""
        def matches(where):
            return bool(where) and where in (media.get("path"), media.get("uri"))

        def queue_of(paths, current):
            if not paths or len(paths) > 1000:
                return None
            if current is not None and not (0 <= current < len(paths)):
                current = None
            items = []
            for index, where in enumerate(paths):
                if where in (media.get("path"), media.get("uri")):
                    items.append(media)
                    continue
                data = {}
                if where.startswith("/"):
                    data["path"] = where
                data["uri"] = where if "://" in where else "file://" + urllib.parse.quote(where)
                described = self.describe_media(where, data)
                if described is not None:
                    if len(paths) <= 100:
                        described = self.fill_locator(described)
                    items.append(described)
            if current is None:
                current = next((index for index, where in enumerate(paths) if matches(where)), None)
            payload = {"items": items}
            if current is not None:
                payload["current"] = current
            return payload

        try:
            playlist = rsimgv.host.call("playlist.get") or {}
        except Exception:
            playlist = {}
        items = [item.get("path") for item in playlist.get("items") or [] if item.get("path")]
        current = playlist.get("current")
        if isinstance(current, int) and 0 <= current < len(items) and matches(items[current]):
            return queue_of(items, current)
        found = next((index for index, where in enumerate(items) if matches(where)), None)
        if found is not None:
            return queue_of(items, found)
        try:
            marked = (rsimgv.host.call("files.marked") or {}).get("paths") or []
        except Exception:
            marked = []
        if len(marked) >= 2:
            return queue_of(list(marked), None)
        return None
    def pause_viewer(self):
        """Pauses the viewer's video when it is playing -- the other side is taking the file from
        here, so only one side should play it."""
        try:
            if rsimgv.host.call("view.info", {}).get("playing"):
                rsimgv.host.call("actions.run", {"name": "video.play-pause"})
        except Exception:
            pass  # A viewer that will not answer has nothing to pause.

    def open_in_stash(self, context):
        """Tells every Stash connected over the websocket to open its page for the media in the viewer."""
        token = context.get("action_token") if isinstance(context, dict) else None

        def done(result):
            try:
                rsimgv.action_done(result, token=token)
            except Exception:
                pass

        media = self.current_media(context or {})
        if media:
            media = self.fill_locator(media)
        timestamp = self.viewer_timestamp(context or {})
        if not media or not (media.get("uri") or media.get("path")):
            message = "Stash: no media is open to send to Stash"
            rsimgv.notify(message, level="error")
            done({"error": message})
            return
        if self.ws is None or self.ws.listener is None:
            address = self.ws.address if self.ws is not None else "ws://127.0.0.1:9876/ws"
            message = f"Stash websocket is not listening on {address}; see the Stash plugin's settings"
            rsimgv.notify(message, level="warning")
            done({"error": message, "media": media})
            return
        playlist = self.outbound_playlist(media)
        sent = self.ws.send_open_media(media, timestamp, playlist)
        if not sent:
            message = f"Stash: no Stash server is connected to {self.ws.address}"
            rsimgv.notify(message, level="warning")
            done({"error": message, "sent": 0, "media": media})
            return
        self.pause_viewer()
        label = media.get("filename") or media.get("path") or media.get("uri") or "the media"
        rsimgv.notify(f"Stash: told Stash to open {label}")
        done({"sent": sent, "media": media, "timestamp": timestamp,
              "playlist": ({"count": len(playlist["items"]), "current": playlist.get("current")}
                           if playlist else None)})

    def refresh_in_stash(self, context):
        """Tells the Stash watching the websocket that the media file in the viewer needs refreshing: Stash
        re-reads its title, thumbnail and file, so its page and player follow what changed on this side."""
        token = context.get("action_token") if isinstance(context, dict) else None

        def done(result):
            try:
                rsimgv.action_done(result, token=token)
            except Exception:
                pass

        media = self.current_media(context or {})
        if media:
            media = self.fill_locator(media)
        if not media or not (media.get("uri") or media.get("path")):
            message = "Stash: no media is open to refresh"
            rsimgv.notify(message, level="error")
            done({"error": message})
            return
        if self.ws is None or self.ws.listener is None:
            address = self.ws.address if self.ws is not None else "ws://127.0.0.1:9876/ws"
            message = f"Stash websocket is not listening on {address}; see the Stash plugin's settings"
            rsimgv.notify(message, level="warning")
            done({"error": message, "media": media})
            return
        sent = self.ws.send_refresh_media(media)
        if not sent:
            message = f"Stash: no Stash server is connected to {self.ws.address}"
            rsimgv.notify(message, level="warning")
            done({"error": message, "sent": 0, "media": media})
            return
        label = media.get("filename") or media.get("path") or media.get("uri") or "the media"
        rsimgv.notify(f"Stash: told Stash to refresh {label}")
        done({"sent": sent, "media": media})

    def focus_stash(self, context):
        """Asks the Stash Focus extension in the browser to bring the window and tab that last received
        open_media to the front. The command goes to one connected Stash tab, whose page hook passes it
        to the extension; the extension remembers the target tab and window itself."""
        token = context.get("action_token") if isinstance(context, dict) else None

        def done(result):
            try:
                rsimgv.action_done(result, token=token)
            except Exception:
                pass

        if self.ws is None or self.ws.listener is None:
            address = self.ws.address if self.ws is not None else "ws://127.0.0.1:9876/ws"
            message = f"Stash websocket is not listening on {address}; see the Stash plugin's settings"
            rsimgv.notify(message, level="warning")
            done({"error": message})
            return
        sent = self.ws.send_focus_tab()
        if not sent:
            message = f"Stash: no Stash server is connected to {self.ws.address}"
            rsimgv.notify(message, level="warning")
            done({"error": message, "sent": 0})
            return
        rsimgv.notify("Stash: asked the browser to focus the open_media tab")
        done({"sent": sent})

    # ---- Commands from Stash over the websocket

    def handle_ws_command(self, command, params):
        """Runs a command Stash sent over the websocket, on a connection thread, and answers it: open_media
        opens the media it names in the viewer, at its timestamp when one is given; refresh_media refreshes
        what the viewer holds of the item it names from the server."""
        if command == "open_media":
            return self.open_media_from_stash(params)
        if command == "refresh_media":
            return self.refresh_media_from_stash(params)
        raise stash_ws.CommandError("unsupported_command", f"no command named {command}")

    def open_media_from_stash(self, params):
        """Opens the media params name -- by kind/id, else oshash, else absolute path -- in rsimgv's viewer,
        seeking to params' timestamp when there is one, and beginning to play it. When params carry a
        playlist, rsimgv's playlist becomes that queue where it differs from the one it holds (items
        that resolve here, in order, with the opened item among them; no queue leaves it alone) and
        playing starts from the opened item; where the opened item is already showing it is
        linked to the queue without being loaded again, so the viewer's steps follow the playlist.
        Runs on a websocket connection thread:
        resolving locators may ask the Stash server, and opening hops to the main thread. The returned dict
        is the command answer's result."""
        locator, timestamp, playlist = self._locator_from(params)
        target, reason = self._resolve_locator(locator)
        if target is None:
            return {"opened": False, "reason": reason, "timestamp_applied": False,
                    "kind": locator.get("kind"), "id": locator.get("id")}
        # The same file may already be showing addressed another way (see _resident_where):
        # remember the form it is held in, so opening it again links and seeks it in place
        # instead of loading it afresh from the resolved form.
        target["resident_where"] = self._resident_where(target)
        plan = self._playlist_plan(locator, target, playlist) if playlist else None
        outcome = self.ws.run_on_main_async(
            lambda finish: self._open_attempts(target, timestamp, finish, plan), timeout=75)
        result = {
            "opened": bool(outcome.get("opened")),
            "timestamp_applied": bool(outcome.get("timestamp_applied")),
            "playing": outcome.get("playing"),
            "kind": target.get("kind"),
            "id": target.get("id"),
            "path": target.get("path"),
            "uri": target.get("uri"),
        }
        if plan is not None:
            result["playlist"] = {"count": len(plan["paths"]), "current": plan["current"],
                                  "skipped": plan["skipped"],
                                  "changed": bool(outcome.get("playlist_changed"))}
        if not result["opened"]:
            result["reason"] = outcome.get("reason") or target.get("fail_reason") or "no-match"
        return result

    def refresh_media_from_stash(self, params):
        """Refreshes what rsimgv shows of a file when params name it -- Stash changed something about it
        (a title, tags, performers, rating, plays, time watched, the file itself) and what rsimgv holds of
        it should not stay stale. The Stash server is asked afresh for the scene or image, the fresh answer
        takes the place of what was remembered of it, and every place rsimgv shows it is filled in again
        from it. Runs on a websocket connection thread: resolving locators and asking the server happen
        here, and refreshing the views hops to the main thread. The returned dict is the command answer's
        result."""
        locator, _timestamp, _playlist = self._locator_from(params)
        target, reason = self._resolve_locator(locator)
        if target is None:
            return {"refreshed": False, "reason": reason,
                    "kind": locator.get("kind"), "id": locator.get("id")}

        if not self._same_file(self.current, target):
            return {"refreshed": False, "reason": "not-shown", "kind": target.get("kind"),
                    "id": target.get("id"), "path": target.get("path")}

        kind, ident, reason = self._item_identity(locator, target)
        if kind is None:
            return {"refreshed": False, "reason": reason, "kind": target.get("kind"),
                    "id": target.get("id"), "path": target.get("path")}
        item_kind = "scene" if kind == "s" else "image"
        try:
            _entry, found = self.filesystem.refresh(kind, ident, self._addresses_of(self.current, target, locator))
        except Exception as exc:
            return {"refreshed": False, "reason": str(exc), "kind": item_kind,
                    "id": ident, "path": target.get("path")}

        location = (self.current.get("path") or self.current.get("uri")
                    or target.get("path") or target.get("uri"))
        metadata = {
            "title": found.get("title"),
            "tags": found.get("tags") or [],
            "performers": found.get("performers") or [],
            "rating": found.get("rating"),
        }
        outcome = self.ws.run_on_main_async(
            lambda finish: self._refresh_viewer_metadata(location, metadata, finish), timeout=30)
        outcome["kind"] = item_kind
        outcome["id"] = ident
        outcome["path"] = target.get("path")
        return outcome

    def _item_identity(self, locator, target):
        """The kind letter (``s`` or ``i``) and id of the Stash item the file is, or (None, None, reason) where
        the server does not settle on one: from the target when it names one, else asking the server by the
        locator's oshash and then its path, as resolving the locator does without taking a local file as
        the answer."""
        kind, ident = target.get("kind"), target.get("id")
        if kind is not None and ident is not None:
            return ("s" if kind == "scene" else "i"), str(ident), None
        if locator.get("oshash"):
            pool = self._narrow(self._items_by_oshash(locator["oshash"]), locator)
            found, reason = self._one_of(pool, locator)
            if found is not None and found.get("kind") is not None:
                return ("s" if found["kind"] == "scene" else "i"), str(found["id"]), None
            if reason == "ambiguous":
                return None, None, reason
        path = locator.get("path") or target.get("path")
        if path:
            size = locator.get("size")
            if size is None and os.path.isfile(path):
                try:
                    size = os.path.getsize(path)
                except OSError:
                    size = None
            pool = self._items_by_path(path, size)
            found, reason = self._one_of(pool, locator)
            if found is not None and found.get("kind") is not None:
                return ("s" if found["kind"] == "scene" else "i"), str(found["id"]), None
            if reason == "ambiguous":
                return None, None, reason
        return None, None, "no-match"

    @staticmethod
    def _addresses_of(*media):
        """Every address the media may be known by, so what was remembered of them is forgotten."""
        uris = set()
        for item in media:
            if not isinstance(item, dict):
                continue
            for key in ("path", "uri"):
                value = item.get(key)
                if isinstance(value, str) and value:
                    uris.add(value)
                    if value.startswith("/"):
                        uris.add("file://" + urllib.parse.quote(value))
        return uris

    @staticmethod
    def _same_file(current, target):
        """Whether the viewer's current media is the file a resolved target names: by absolute path, by
        oshash, or by the same scene or image -- a file renamed or moved is still the file being shown."""
        if current is None:
            return False
        if current.get("path") and current.get("path") == target.get("path"):
            return True
        if current.get("oshash") and current.get("oshash") == target.get("oshash"):
            return True
        return (current.get("kind") is not None
                and current.get("kind") == target.get("kind")
                and current.get("id") == target.get("id"))

    def _resident_where(self, target):
        """Where the file the viewer already shows is addressed, where it is the file target
        names in another form: streamed from Stash where the target resolved to the copy on this
        computer (or the other way round), or in a gallery folder rather than its category. The
        same scene by kind/id, the same local path, or -- for a local showing of a streamed
        target -- the same oshash. None where what is showing is a different file (or nothing).
        Runs on a connection thread; hashing a local showing reads its first and last 64 KiB."""
        current = self.current
        if not current:
            return None
        if self._same_file(current, target):
            return current.get("path") or current.get("uri")
        path, wanted = current.get("path"), target.get("oshash")
        if path and wanted and os.path.isfile(path):
            try:
                found = oshash(path, os.path.getsize(path))
            except Exception:
                found = None
            if found is not None and f"{found:016x}" == str(wanted).lower():
                return path
        return None

    def _refresh_viewer_metadata(self, location, metadata, finish):
        """Shows what the server now says of the item at ``location`` everywhere rsimgv shows it, on the main
        thread, finishing with the outcome."""
        try:
            rsimgv.host.call("view.refresh_metadata", {"path": location, "metadata": metadata})
            finish({"refreshed": True})
        except Exception as exc:
            finish({"refreshed": False, "reason": str(exc)})

    def _playlist_plan(self, locator, target, playlist):
        """The playlist a command asks for, resolved: the paths to queue, in order, and which of them is
        current (the opened item). Items are the command's locators resolved as the opened item was;
        one that resolves nowhere is skipped and counted. The opened item is always in the queue: where
        the command's list does not hold it, it is put in at the command's current index (or the front).
        Runs on a connection thread, resolving as _resolve_locator does."""
        entries = []  # (sent index, target)
        skipped = 0
        for index, item_locator in enumerate(playlist["locators"]):
            resolved, _reason = self._resolve_locator(item_locator)
            if resolved is None:
                skipped += 1
            else:
                entries.append((index, resolved))

        # The opened item may already be showing in another form -- streamed from Stash where it
        # resolved to the copy on this computer, or the other way round, or in a gallery folder
        # rather than its category. Queue it in the form the viewer holds it, so linking the
        # playlist to what is showing needs no reload; it is the same file either way.
        resident_where = target.get("resident_where")

        def where_of(one):
            if resident_where and (
                    (one.get("kind") is not None and one.get("kind") == target.get("kind")
                     and one.get("id") == target.get("id"))
                    or (one.get("path") and one.get("path") == target.get("path"))
                    or one.get("uri") == target.get("uri")):
                return resident_where
            return one.get("path") or one.get("uri")

        # One entry per place: the same file named twice is one playlist item.
        unique, seen = [], set()
        for index, resolved in entries:
            where = where_of(resolved)
            if where not in seen:
                seen.add(where)
                unique.append((index, resolved))
        entries = unique
        wanted = where_of(target)
        positions = [position for position, (_index, resolved) in enumerate(entries)
                     if where_of(resolved) == wanted]
        if positions:
            current = positions[0]
        else:
            # Put the opened item where the command's current index falls among the resolved items.
            asked = playlist.get("current")
            current = 0
            if asked is not None:
                current = sum(1 for index, _resolved in entries if index < asked)
            current = max(0, min(current, len(entries)))
            entries.insert(current, (-1, target))
        return {"paths": [where_of(resolved) for _index, resolved in entries],
                "current": current, "skipped": skipped}

    def _locator_from(self, params):
        """The identifying fields of an open_media command's media, its timestamp, and its queue: a locator
        dict, a float or None, and a playlist spec ({"locators": [...], "current": int or None}) or None.
        Raises CommandError(invalid_params) for anything malformed: a media that names nothing, a kind
        without its id, a non-hex oshash, a relative path, a bad timestamp, a malformed playlist."""
        media = params.get("media") if isinstance(params, dict) else None
        if not isinstance(media, dict):
            raise stash_ws.CommandError("invalid_params", "open_media params hold a media object")
        locator = self._media_locator(media)
        timestamp = params.get("timestamp")
        if timestamp is not None:
            if isinstance(timestamp, bool) or not isinstance(timestamp, (int, float)) or not timestamp >= 0:
                raise stash_ws.CommandError("invalid_params", "timestamp is a number of seconds, 0 or more")
            timestamp = float(timestamp)
        return locator, timestamp, self._playlist_from(params.get("playlist"))

    @staticmethod
    def _playlist_from(raw):
        """Validates a command's playlist: a queue of media locators with an optional current index into
        them. None when the command carries no playlist."""
        if raw is None:
            return None

        def bad(text):
            raise stash_ws.CommandError("invalid_params", text)

        if not isinstance(raw, dict):
            bad("playlist is an object with items")
        items = raw.get("items")
        if not isinstance(items, list) or not items:
            bad("playlist items is a non-empty list of media objects")
        if len(items) > 1000:
            bad("playlist items has at most 1000 entries")
        locators = []
        for index, item in enumerate(items):
            if not isinstance(item, dict):
                bad(f"playlist item {index} is a media object")
            try:
                locators.append(Plugin._media_locator(item))
            except stash_ws.CommandError as exc:
                bad(f"playlist item {index}: {exc.message}")
        current = raw.get("current")
        if current is not None:
            if isinstance(current, bool) or not isinstance(current, int) or not 0 <= current < len(items):
                bad("playlist current is an index into items")
        return {"locators": locators, "current": current}

    @staticmethod
    def _media_locator(media):
        """One media object's identifying fields, validated: kind/id together, a 16-hex oshash, an absolute
        path, at least one of the three. Raises CommandError(invalid_params)."""
        def bad(text):
            raise stash_ws.CommandError("invalid_params", text)

        kind, ident = media.get("kind"), media.get("id")
        if (kind is None) != (ident is None):
            bad("kind and id come together")
        if kind is not None:
            if kind not in ("scene", "image"):
                bad(f"kind is scene or image, not {kind!r}")
            if isinstance(ident, bool) or not str(ident).isdecimal():
                bad(f"id is {ident!r}, not a Stash id")
            ident = str(ident)
        oshash = media.get("oshash")
        if oshash is not None:
            if (not isinstance(oshash, str) or len(oshash) != 16
                    or any(char not in "0123456789abcdefABCDEF" for char in oshash)):
                bad("oshash is 16 hex characters")
            oshash = oshash.lower()
        path = media.get("path")
        if path is not None and (not isinstance(path, str) or not os.path.isabs(path)):
            bad("path is an absolute path")
        size = media.get("size")
        if isinstance(size, float) and size.is_integer():
            size = int(size)
        if size is not None and (isinstance(size, bool) or not isinstance(size, int) or size < 0):
            bad("size is a number of bytes, 0 or more")
        if kind is None and oshash is None and path is None:
            bad("media names no kind/id, oshash or path")
        return {"kind": kind, "id": ident, "oshash": oshash, "path": path, "size": size}

    def _resolve_locator(self, locator):
        """Where a locator's media is opened from -- a target dict with folder, name, kind, id, path and uri
        -- or (None, reason) when nothing answers to it. Runs on a worker thread: it may ask the server.
        Kind/id wins outright; oshash and path are tried in order, an oshash with no match falling through
        to the path."""
        kind, ident = locator.get("kind"), locator.get("id")
        if kind is not None:
            letter = "s" if kind == "scene" else "i"
            if self.filesystem is None:
                raise RuntimeError("the Stash plugin is not running")
            try:
                entry = self.filesystem.entry(letter, ident)
            except FileNotFoundError:
                return None, "not-found"
            local = self.filesystem.on_this_computer(entry)
            return self._target(kind, ident, local, entry), None
        if locator.get("oshash"):
            pool = self._narrow(self._items_by_oshash(locator["oshash"]), locator)
            target, reason = self._one_of(pool, locator)
            if target is not None or reason == "ambiguous":
                return target, reason
        if locator.get("path"):
            path = locator["path"]
            if os.path.isfile(path):
                return self._local_target(path, kind, ident), None
            pool = self._items_by_path(path, locator.get("size"))
            return self._one_of(pool, locator)
        return None, "no-match"

    def _one_of(self, pool, locator):
        """The one target a candidate pool settles on, or why not: (target, None), (None, "ambiguous") for
        several, (None, "no-match") for none."""
        unique = {}
        for letter, item, held in pool:
            unique.setdefault((letter, str(item.get("id"))), (letter, item, held))
        if len(unique) == 1:
            letter, item, held = next(iter(unique.values()))
            return self._candidate_target(letter, item, held), None
        if len(unique) > 1:
            return None, "ambiguous"
        return None, "no-match"

    @staticmethod
    def _narrow(pool, locator):
        """Narrows candidates by the locator's path, then its size, each only where it still leaves some:
        a candidate the hash found is not thrown away for disagreeing about its path."""
        if locator.get("path"):
            narrowed = [candidate for candidate in pool if candidate[2].get("path") == locator["path"]]
            if narrowed:
                pool = narrowed
        if locator.get("size") is not None:
            narrowed = [candidate for candidate in pool if candidate[2].get("size") == locator["size"]]
            if narrowed:
                pool = narrowed
        return pool

    def _items_by_oshash(self, oshash):
        """The server's (kind letter, item, file) triples whose file has this oshash, scenes and images.
        Empty when the server cannot be asked: an oshash nobody can check matches nothing here."""
        found = []
        criterion = {"oshash": {"value": oshash, "modifier": "EQUALS"}}
        try:
            scenes = self.sync.scenes(criterion) if self.sync is not None else []
        except Exception:
            scenes = []
        for item in scenes:
            for held in item.get("files") or []:
                if any(str(print_.get("value") or "").lower() == oshash
                       for print_ in held.get("fingerprints") or []):
                    found.append(("s", item, held))
        try:
            result = self.filesystem.server.query(
                f"query($filter: FindFilterType, $criteria: ImageFilterType) {{ findImages(filter: $filter, "
                f"image_filter: $criteria) {{ images {{ {IMAGE_FIELDS} }} }} }}",
                {"filter": {"per_page": 25}, "criteria": criterion})
            images = result["findImages"]["images"]
        except Exception:
            images = []
        for item in images:
            for held in item.get("visual_files") or []:
                if any(str(print_.get("value") or "").lower() == oshash
                       for print_ in held.get("fingerprints") or []):
                    found.append(("i", item, held))
        return found

    def _items_by_path(self, path, size):
        """The server's scenes and images with a file at ``path`` (and of ``size`` when given)."""
        found = []
        criterion = {"path": {"value": path, "modifier": "EQUALS"}}
        try:
            scenes = self.sync.scenes(criterion) if self.sync is not None else []
        except Exception:
            scenes = []
        pools = [("s", item, held) for item in scenes for held in item.get("files") or []
                 if held.get("path") == path and (size is None or held.get("size") == size)]
        try:
            result = self.filesystem.server.query(
                f"query($filter: FindFilterType, $criteria: ImageFilterType) {{ findImages(filter: $filter, "
                f"image_filter: $criteria) {{ images {{ {IMAGE_FIELDS} }} }} }}",
                {"filter": {"per_page": 25}, "criteria": criterion})
            images = result["findImages"]["images"]
        except Exception:
            images = []
        pools += [("i", item, held) for item in images for held in item.get("visual_files") or []
                  if held.get("path") == path and (size is None or held.get("size") == size)]
        return pools

    @staticmethod
    def _local_target(path, kind=None, ident=None, oshash_value=None):
        return {
            "folder": os.path.dirname(path) or "/",
            "name": os.path.basename(path),
            "kind": kind,
            "id": ident,
            "path": path,
            "uri": "file://" + urllib.parse.quote(path),
            "oshash": oshash_value,
            "fail_reason": "no-match",
        }

    def _target(self, kind, ident, local, entry):
        """Where an identified-by-id item is opened from: its copy on this computer when it has one, else
        its address in the Stash tree (whose folder is its category, and whose name the entry gives)."""
        if local:
            return self._local_target(local, kind, ident, entry.get("oshash"))
        letter = "s" if kind == "scene" else "i"
        category = "Scenes" if letter == "s" else "Images"
        name = entry.get("name") or f"[{letter}{ident}]"
        target = {
            "folder": SCHEME_ROOT + category,
            "name": name,
            "kind": kind,
            "id": ident,
            "path": None,
            "uri": SCHEME_ROOT + category + "/" + urllib.parse.quote(name),
            "oshash": entry.get("oshash"),
            "fail_reason": "not-found",
        }
        return target

    def _candidate_target(self, letter, item, held):
        """Where a server match is opened from: the file's local path when that file is on this computer,
        else the item's address in the Stash tree, named as the filesystem names it."""
        kind = "scene" if letter == "s" else "image"
        ident = str(item.get("id"))
        server_path = held.get("path")
        if server_path and os.path.isfile(server_path):
            held_hash = next((str(f.get("value")).lower() for f in held.get("fingerprints") or []
                              if f.get("type") == "oshash" and f.get("value")), None)
            return self._local_target(server_path, kind, ident, held_hash)
        entry = file_entry(letter, item)
        return self._target(kind, ident, None, entry or {"name": f"[{letter}{ident}]"})

    def _open_attempts(self, target, timestamp, finish, playlist=None):
        """Opens ``target`` in the viewer, begins playing it, and seeks to ``timestamp``, on the main
        thread, finishing with the outcome. A folder still listing is retried for a while -- selecting an
        item the browse view has not loaded yet fails with "no item ... in the selected tab", and a large
        folder (a Stash category above all) can take a minute to list. Without a playlist the viewer is
        shown the selected item with win.toggle-viewer while it is closed and with cursor.activate while
        it is showing something else (toggle-viewer would only hide it); with one, rsimgv's playlist is
        made the command's queue -- only where the queue differs from the playlist it holds, the
        playlist is left alone where it does not -- and playing starts from the opened item
        (playlist.play, then stepping to it). Where the opened item is already showing, it is not
        loaded again: a changed queue is linked to it (playlist.play on its place in the queue, so
        the viewer's steps follow the playlist) and a timestamp seeks it where it stands. A video
        that is paused is set playing. The seek is verified: a player still
        loading can drop an early seek and start from the beginning (or a saved position) instead, so
        seeking waits until the duration is known and is reissued until the position actually reaches
        the timestamp."""
        folder, name = target["folder"], target["name"]
        # Selecting by name is the route; the item's own address or path may be how the tab knows it.
        candidates = [name]
        for extra in (target.get("uri"), target.get("path")):
            if extra and extra not in candidates:
                candidates.append(extra)
        state = {"attempts": 0, "navigated": False, "toggled": False, "activated": False,
                 "seek_tries": 0, "play_tries": 0, "seek_issued": False, "seek_seen": 0,
                 "last_position": None, "playlist_set": False, "playlist_changed": False,
                 "played": False, "finished": False}

        def done(result):
            if not state["finished"]:
                state["finished"] = True
                finish(result)

        def result(opened, applied=False, playing=None, reason=None):
            return {"opened": opened, "timestamp_applied": applied, "playing": playing,
                    "playlist_changed": state["playlist_changed"],
                    "reason": reason or target.get("fail_reason") or "no-match"}

        # Stash told rsimgv to open this file: take focus, so the file opens where the user is
        # taken.
        try:
            rsimgv.host.call("actions.run", {"name": "win.present"})
        except Exception:
            pass

        def view_info():
            try:
                return rsimgv.host.call("view.info") or {}
            except Exception:
                return {}

        def schedule():
            try:
                from gi.repository import GLib
                GLib.timeout_add(200, attempt)
            except Exception:
                rsimgv.ui.idle_add(attempt)

        def retry():
            if state["attempts"] >= 300:
                done(result(False))
            else:
                schedule()

        def finish_opened(info, applied=False):
            """The item is open: begin playing it when it is a paused video, then finish. ``playing`` in
            the result says whether it is playing (None for a picture)."""
            mime = str(info.get("mime_type") or "")
            playing = info.get("playing") if mime.startswith("video/") else None
            if mime.startswith("video/") and info.get("playing") is False and state["play_tries"] < 5:
                state["play_tries"] += 1
                try:
                    rsimgv.host.call("actions.run", {"name": "video.play-pause"})
                except Exception:
                    pass
                schedule()
                return
            done(result(True, applied=applied, playing=playing))

        def seek_stage(info):
            """Seeks to the timestamp and verifies the seek landed. Reaching the timestamp only counts once
            this command has sought there itself -- a position the player resumed from (ahead of the
            timestamp for a re-watched file) is not the timestamp, however far past it sits -- and only
            when the position is near it on two checks in a row: a player still loading can drop an early
            seek or apply the saved position over it after it first reports the target, which shows up as
            the position jumping away, and then the seek is issued again."""
            if timestamp is None:
                finish_opened(info)
                return
            mime = str(info.get("mime_type") or "")
            if mime.startswith("image/"):
                finish_opened(info)
                return
            duration = info.get("duration")
            if duration is None:
                # The player has not loaded the video yet: an early seek is dropped. Wait out the whole
                # attempt budget (a streamed file can take a while to prepare), not a shorter cap.
                if state["attempts"] >= 300:
                    finish_opened(info)
                else:
                    schedule()
                return
            position = info.get("position")
            if position is None:
                if state["attempts"] >= 300:
                    finish_opened(info)
                else:
                    schedule()
                return
            position = float(position)
            reached = min(timestamp, float(duration))
            jumped = (state["seek_issued"] and state["last_position"] is not None
                      and abs(position - state["last_position"]) > 2.0)
            state["last_position"] = position
            near = reached - 0.5 <= position <= reached + 2.0
            if state["seek_issued"] and not jumped and (near or (state["seek_seen"] and position > reached)):
                state["seek_seen"] += 1
                if state["seek_seen"] >= 2:
                    finish_opened(info, applied=True)
                else:
                    schedule()
                return
            state["seek_seen"] = 0
            if state["seek_tries"] >= 30:
                finish_opened(info)
                return
            state["seek_tries"] += 1
            state["seek_issued"] = True
            try:
                rsimgv.host.call("view.seek_to", {"seconds": timestamp})
            except Exception:
                pass
            schedule()

        def showing_target(info):
            """Whether the viewer already shows the opened item: the same file name in the same
            folder (its directory, where the viewer names one), so another file that merely
            shares the name elsewhere is not taken for it; or the same file addressed another
            way (streamed where it resolved to the copy on this computer, or the other way
            round), which the command's resolution recognised in target's resident_where."""
            if not info:
                return False
            if info.get("filename") == name:
                directory = info.get("directory")
                if not directory or not folder or str(directory).rstrip("/") == str(folder).rstrip("/"):
                    return True
            resident = target.get("resident_where")
            if resident:
                held = urllib.parse.unquote(str(resident).rstrip("/").rsplit("/", 1)[-1])
                if info.get("filename") == held:
                    return True
            return False

        def playlist_stage():
            """Starts the command's queue playing from the opened item: playlist.play once, then step to
            its place while the viewer is not showing it yet. Only for an item the viewer does not
            show yet; one it shows is linked to the queue in attempt, without being loaded again."""
            if state["attempts"] >= 300:
                done(result(False))
                return
            if not state["played"]:
                state["played"] = True
                try:
                    rsimgv.host.call("actions.run", {"name": "playlist.play"})
                except Exception:
                    pass
                schedule()
                return
            try:
                current = rsimgv.host.call("playlist.get").get("current")
            except Exception:
                current = None
            wanted = playlist["current"]
            if isinstance(current, int) and current != wanted:
                step = "next" if current < wanted else "previous"
                try:
                    rsimgv.host.call("actions.run", {"name": "playlist.step", "target": step})
                except Exception:
                    pass
            schedule()

        def playlist_apply(info):
            """Makes the command's queue the playlist, once: where the playlist already holds those
            items in that order it is left exactly as it is (only its current item aligned to the
            opened item, where that item is already showing, so the viewer's steps name it);
            where it differs it is replaced in one change, which keeps whatever is showing loaded
            at its new place. No queue in the command never reaches here, so the playlist is then
            left alone."""
            try:
                held = rsimgv.host.call("playlist.get") or {}
                # Spellings differ by sender (a quote here escapes what rsimgv leaves bare, and
                # the other way round); compare the names the paths denote.
                current_paths = [urllib.parse.unquote(item.get("path") or "")
                                 for item in held.get("items") or [] if isinstance(item, dict)]
            except Exception:
                current_paths = None
            if current_paths == [urllib.parse.unquote(path) for path in playlist["paths"]]:
                if showing_target(info):
                    try:
                        rsimgv.host.call("playlist.set_current", {"index": playlist["current"]})
                    except Exception:
                        pass
            else:
                try:
                    replaced = rsimgv.host.call("playlist.replace",
                                                {"paths": playlist["paths"], "current": playlist["current"]}) or {}
                    state["playlist_changed"] = bool(replaced.get("changed"))
                except Exception:
                    # An rsimgv without playlist.replace: clear and re-add, then put the
                    # playlist on the opened item.
                    rsimgv.host.call("playlist.clear", {})
                    rsimgv.host.call("playlist.add", {"paths": playlist["paths"]})
                    state["playlist_changed"] = True
                    try:
                        rsimgv.host.call("playlist.set_current", {"index": playlist["current"]})
                    except Exception:
                        pass
            state["playlist_set"] = True

        def attempt():
            if state["finished"]:
                return False
            if self.ws is None or self.ws.stopped:
                done(result(False))
                return False
            state["attempts"] += 1
            try:
                info = view_info()
                already = showing_target(info)
                if playlist and not state["playlist_set"]:
                    try:
                        playlist_apply(info)
                    except Exception:
                        retry()
                        return False
                    schedule()
                    return False
                if already:
                    # The opened item is already showing, loaded and playing where it stands:
                    # load nothing again. With a queue, link it to the playlist first
                    # (playlist.play on its place there -- the playlist was aligned to it above,
                    # or replaced with it current -- so the viewer's previous/next steps follow
                    # the playlist's items, not the folder's); then a timestamp seeks it here.
                    if playlist and not state["played"]:
                        state["played"] = True
                        try:
                            rsimgv.host.call("actions.run", {"name": "playlist.play"})
                        except Exception:
                            pass
                        schedule()
                        return False
                    seek_stage(info)
                    return False
                if playlist:
                    # Not showing the opened item yet: the playlist takes the viewer over and
                    # playing starts from its place in the queue.
                    playlist_stage()
                    return False
                if not state["navigated"]:
                    rsimgv.host.call("navigate.to", {"path": folder})
                    state["navigated"] = True
                selected = False
                for candidate in candidates:
                    try:
                        rsimgv.host.call("files.select", {"file": candidate})
                    except Exception:
                        continue
                    # A select answered while the folder is still listing is arranged for when it
                    # lists; only proceed once it has actually landed, or activating would open
                    # whatever the browse view happens to have selected.
                    try:
                        chosen = (rsimgv.host.call("files.selected") or {}).get("name")
                    except Exception:
                        chosen = None
                    wanted = name if candidate == name else urllib.parse.unquote(
                        candidate.rstrip("/").rsplit("/", 1)[-1])
                    selected = chosen is not None and chosen in (candidate, wanted)
                    break
                if not selected:
                    retry()
                    return False
                info = view_info()
                if showing_target(info):
                    schedule()
                elif info and not state["activated"]:
                    state["activated"] = True
                    params = {"name": "cursor.activate"}
                    if timestamp is not None:
                        params["target"] = "from-start"
                    try:
                        rsimgv.host.call("actions.run", params)
                    except Exception:
                        pass
                    schedule()
                elif not info and not state["toggled"]:
                    state["toggled"] = True
                    try:
                        rsimgv.host.call("actions.run", {"name": "win.toggle-viewer"})
                    except Exception:
                        pass
                    schedule()
                else:
                    schedule()
            except Exception:
                retry()
            return False

        attempt()

    def create_filesystem(self, scheme):
        return self.filesystem