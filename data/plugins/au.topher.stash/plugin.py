"""Stash Browser: browse a Stash server's library from a sidebar in rsimgv.

The library is read through Stash's GraphQL API. rsimgv's viewer shows files, so an item is opened in one of
three ways: the original file when this computer has it, a small playlist file that points the video player at
the server's stream, or a downloaded copy.

Network requests run on worker threads. Their results are posted back to the GTK main thread with
``rsimgv.ui.idle_add``.
"""

import collections
import hashlib
import http.client
import json
import os
import queue
import random
import shutil
import threading
import time
import urllib.error
import urllib.parse
import urllib.request

import gi

gi.require_version("Gdk", "4.0")
gi.require_version("Gtk", "4.0")
import rsimgv
from gi.repository import Gdk, GdkPixbuf, GLib, Gtk, Pango

NAME = "Stash"

DEFAULTS = {
    "server_url": "http://localhost:9999",
    "api_key_env": "STASH_API_KEY",
    "api_key_file": "",
    "use_local_files": True,
    "path_map": "",
    "video_mode": "stream",
    "page_size": 40,
    "timeout_seconds": 30,
}
LIMITS = {"page_size": (10, 200), "timeout_seconds": (5, 600)}

THUMBNAIL_PIXELS = 150
THUMBNAIL_WORKERS = 4
THUMBNAIL_CACHE = 400
CHUNK = 256 * 1024
# What a failing connection raises, apart from the errors this plugin raises itself.
NETWORK_ERRORS = (OSError, http.client.HTTPException)

# -- what can be listed ---------------------------------------------------

SCENE_FIELDS = """
id title date rating100
files { path basename size duration width height }
paths { screenshot stream }
studio { name }
performers { name }
"""

IMAGE_FIELDS = """
id title date rating100
paths { thumbnail image }
visual_files {
  ... on ImageFile { path basename size width height }
  ... on VideoFile { path basename size width height duration }
}
"""

GALLERY_FIELDS = """
id title date image_count
folder { path }
files { basename }
paths { cover }
"""


class Kind:
    """A list the server can be asked for: its query, the fields of an item, and the ways to sort it."""

    def __init__(self, key, label, query, result, filter_type, filter_name, fields, sorts):
        self.key = key
        self.label = label
        self.result = result
        self.filter_name = filter_name
        self.sorts = sorts
        self.document = (
            f"query($filter: FindFilterType, $item_filter: {filter_type}) "
            f"{{ {query}(filter: $filter, {filter_name}: $item_filter) {{ count {result} {{ {fields} }} }} }}"
        )
        self.query = query


# Each sort is (label, Stash sort name, descending by default).
KINDS = {
    kind.key: kind
    for kind in (
        Kind("scenes", "Scenes", "findScenes", "scenes", "SceneFilterType", "scene_filter", SCENE_FIELDS, (
            ("Added", "created_at", True), ("Date", "date", True), ("Title", "title", False),
            ("Rating", "rating", True), ("Duration", "duration", True), ("Random", "random", False),
        )),
        Kind("images", "Images", "findImages", "images", "ImageFilterType", "image_filter", IMAGE_FIELDS, (
            ("Added", "created_at", True), ("Path", "path", False), ("Date", "date", True),
            ("Title", "title", False), ("Rating", "rating", True), ("File size", "filesize", True),
            ("Random", "random", False),
        )),
        Kind("galleries", "Galleries", "findGalleries", "galleries", "GalleryFilterType", "gallery_filter",
             GALLERY_FIELDS, (
                 ("Added", "created_at", True), ("Date", "date", True), ("Title", "title", False),
                 ("Rating", "rating", True), ("Images", "images_count", True), ("Random", "random", False),
             )),
        Kind("performers", "Performers", "findPerformers", "performers", "PerformerFilterType",
             "performer_filter", "id name scene_count image_path", (
                 ("Name", "name", False), ("Added", "created_at", True), ("Rating", "rating", True),
                 ("Scenes", "scenes_count", True), ("Random", "random", False),
             )),
        Kind("studios", "Studios", "findStudios", "studios", "StudioFilterType", "studio_filter",
             "id name scene_count image_path", (
                 ("Name", "name", False), ("Added", "created_at", True), ("Scenes", "scenes_count", True),
                 ("Random", "random", False),
             )),
        Kind("tags", "Tags", "findTags", "tags", "TagFilterType", "tag_filter",
             "id name scene_count image_path", (
                 ("Name", "name", False), ("Scenes", "scenes_count", True), ("Added", "created_at", True),
             )),
        Kind("groups", "Groups", "findGroups", "groups", "GroupFilterType", "group_filter",
             "id name scene_count image_path: front_image_path", (
                 ("Name", "name", False), ("Date", "date", True), ("Added", "created_at", True),
             )),
    )
}

ROOT_KINDS = ("scenes", "images", "galleries", "performers", "studios", "tags", "groups")

# What can be listed inside an item of each kind.
SCOPED_KINDS = {
    "performers": ("scenes", "images", "galleries"),
    "studios": ("scenes", "images", "galleries"),
    "tags": ("scenes", "images", "galleries"),
    "groups": ("scenes",),
    "galleries": ("images",),
}


def scope_filter(scope_kind, scope_id):
    """The item filter that limits a list to what belongs to one performer, studio, tag, group or gallery."""
    value = {"value": [scope_id], "modifier": "INCLUDES"}
    if scope_kind in ("studios", "tags", "groups"):
        value["depth"] = 0
    return {scope_kind: value}


# -- the server -----------------------------------------------------------


class StashError(Exception):
    pass


class Client:
    def __init__(self, url, api_key, timeout):
        url = url.strip()
        if url and "://" not in url:
            url = "http://" + url
        url = url.rstrip("/")
        url = url.removesuffix("/graphql")
        parts = urllib.parse.urlsplit(url)
        if parts.scheme not in ("http", "https") or not parts.netloc:
            raise StashError("set the server URL, such as http://localhost:9999, in the plugin settings")
        self.url = url
        self.api_key = api_key
        self.timeout = timeout
        self._origin = (parts.scheme, parts.netloc)

    def media_url(self, url):
        """A URL the server gave, moved to the configured address.

        The server builds URLs from the address it believes it has, which can differ behind a proxy or in a
        container. Moving them also keeps the API key from being sent anywhere else.
        """
        parts = urllib.parse.urlsplit(urllib.parse.urljoin(self.url + "/", url))
        return urllib.parse.urlunsplit(self._origin + (parts.path, parts.query, parts.fragment))

    def stream_url(self, url):
        """The stream URL with the API key in it, since the video player cannot send the header."""
        url = self.media_url(url)
        if not self.api_key:
            return url
        parts = urllib.parse.urlsplit(url)
        query = urllib.parse.parse_qsl(parts.query, keep_blank_values=True)
        if not any(key.lower() == "apikey" for key, _ in query):
            query.append(("apikey", self.api_key))
        return urllib.parse.urlunsplit(parts._replace(query=urllib.parse.urlencode(query)))

    def open(self, url, data=None, headers=None):
        request = urllib.request.Request(url, data=data, headers=headers or {})
        if self.api_key:
            # Not repeated on a redirect, which could lead to another host.
            request.add_unredirected_header("ApiKey", self.api_key)
        try:
            return urllib.request.urlopen(request, timeout=self.timeout)
        except urllib.error.HTTPError as exc:
            if exc.code in (401, 403):
                raise StashError("the server refused access; check the API key") from exc
            detail = _error_detail(exc)
            raise StashError(f"HTTP {exc.code} {exc.reason}{': ' + detail if detail else ''}") from exc
        except urllib.error.URLError as exc:
            raise StashError(f"cannot reach {self.url}: {exc.reason}") from exc
        except (*NETWORK_ERRORS, ValueError) as exc:
            raise StashError(f"cannot reach {self.url}: {exc}") from exc

    def query(self, document, variables):
        body = json.dumps({"query": document, "variables": variables}).encode("utf-8")
        headers = {"Content-Type": "application/json", "Accept": "application/json"}
        try:
            with self.open(self.url + "/graphql", body, headers) as response:
                reply = json.load(response)
        except (*NETWORK_ERRORS, ValueError) as exc:
            raise StashError(f"the reply from {self.url} could not be read; is it a Stash server? ({exc})") from exc
        if not isinstance(reply, dict):
            raise StashError("the server sent an unexpected reply")
        errors = reply.get("errors")
        if errors:
            raise StashError(str(errors[0].get("message", errors[0])))
        return reply.get("data") or {}

    def find(self, kind, view, page, page_size):
        """One page of the view's list: the items, and how many there are in all."""
        sort = view.sort
        if sort == "random":
            # A seed keeps the order the same from one page to the next.
            sort = f"random_{view.seed}"
        search = {
            "page": page,
            "per_page": page_size,
            "sort": sort,
            "direction": "DESC" if view.descending else "ASC",
        }
        if view.search:
            search["q"] = view.search
        item_filter = scope_filter(view.scope[0], view.scope[1]) if view.scope else None
        data = self.query(kind.document, {"filter": search, "item_filter": item_filter})
        result = data.get(kind.query) or {}
        return result.get(kind.result) or [], int(result.get("count") or 0)


def _error_detail(error):
    """The message in a failed request's body, if it has one."""
    try:
        reply = json.loads(error.read(65536))
        return str(reply["errors"][0]["message"])
    except (*NETWORK_ERRORS, ValueError, KeyError, IndexError, TypeError):
        return ""


# -- items ----------------------------------------------------------------


def first_file(kind_key, item):
    files = item.get("files" if kind_key == "scenes" else "visual_files") or []
    return next((entry for entry in files if entry), {})


def title_of(kind_key, item):
    if item.get("name"):
        return item["name"]
    if item.get("title"):
        return item["title"]
    if kind_key == "galleries":
        folder = (item.get("folder") or {}).get("path")
        files = item.get("files") or []
        if folder:
            return os.path.basename(folder.rstrip("/\\"))
        if files:
            return files[0].get("basename") or f"Gallery {item['id']}"
        return f"Gallery {item['id']}"
    basename = first_file(kind_key, item).get("basename")
    return basename or f"{KINDS[kind_key].label[:-1]} {item['id']}"


def format_duration(seconds):
    seconds = int(seconds)
    hours, rest = divmod(seconds, 3600)
    minutes, seconds = divmod(rest, 60)
    return f"{hours}:{minutes:02}:{seconds:02}" if hours else f"{minutes}:{seconds:02}"


def format_size(size):
    for unit in ("B", "KB", "MB"):
        if size < 1000:
            return f"{size:.0f} {unit}"
        size /= 1000
    return f"{size:.1f} GB"


def subtitle_of(kind_key, item):
    parts = []
    if kind_key in ("scenes", "images"):
        entry = first_file(kind_key, item)
        if entry.get("duration"):
            parts.append(format_duration(entry["duration"]))
        if entry.get("width") and entry.get("height"):
            parts.append(f"{entry['width']}×{entry['height']}")
    elif kind_key == "galleries":
        parts.append(f"{item.get('image_count') or 0} images")
    else:
        parts.append(f"{item.get('scene_count') or 0} scenes")
    return " · ".join(parts)


def tooltip_of(kind_key, item):
    lines = [title_of(kind_key, item)]
    studio = (item.get("studio") or {}).get("name")
    if studio:
        lines.append(studio)
    performers = ", ".join(entry["name"] for entry in item.get("performers") or [])
    if performers:
        lines.append(performers)
    details = [item.get("date") or ""]
    if item.get("rating100") is not None:
        details.append(f"rated {item['rating100']}/100")
    size = first_file(kind_key, item).get("size") if kind_key in ("scenes", "images") else None
    if size:
        details.append(format_size(int(size)))
    detail = " · ".join(part for part in details if part)
    if detail:
        lines.append(detail)
    return "\n".join(lines)


def thumbnail_of(kind_key, item):
    paths = item.get("paths") or {}
    if kind_key == "scenes":
        return paths.get("screenshot")
    if kind_key == "images":
        return paths.get("thumbnail")
    if kind_key == "galleries":
        return paths.get("cover")
    return item.get("image_path")


# -- files ----------------------------------------------------------------


def parse_path_map(text):
    """``server=local`` pairs, one per line or separated by semicolons, longest server folder first."""
    pairs = []
    for line in text.replace(";", "\n").splitlines():
        server, separator, local = line.partition("=")
        server, local = server.strip(), local.strip()
        if separator and server and local:
            pairs.append((server.replace("\\", "/").rstrip("/"), os.path.expanduser(local)))
    return sorted(pairs, key=lambda pair: len(pair[0]), reverse=True)


def local_file(server_path, size, path_map):
    """Where this computer has the server's file, or None. The size must match, to not open another file."""
    if not server_path:
        return None
    normal = server_path.replace("\\", "/")
    path = server_path
    for server, local in path_map:
        if normal == server or normal.startswith(server + "/"):
            path = os.path.join(local, normal[len(server):].lstrip("/"))
            break
    if not os.path.isabs(path):
        return None
    try:
        if os.path.isfile(path) and (size is None or os.path.getsize(path) == int(size)):
            return path
    except (OSError, ValueError):
        return None
    return None


def safe_name(title, suffix):
    """A file name made from ``title``, ending in ``suffix``, that is short enough for any filesystem."""
    cleaned = "".join("_" if char in "/\\" or ord(char) < 32 else char for char in title).strip().lstrip(".")
    limit = 200 - len(suffix.encode("utf-8"))
    cleaned = cleaned.encode("utf-8")[:max(limit, 0)].decode("utf-8", "ignore").strip()
    return (cleaned or "item") + suffix


class Target:
    """One item to be made into a file the viewer can show."""

    def __init__(self, kind_key, item):
        entry = first_file(kind_key, item)
        paths = item.get("paths") or {}
        self.id = str(item["id"])
        self.kind = kind_key
        self.title = title_of(kind_key, item)
        self.server_path = entry.get("path")
        self.size = int(entry["size"]) if entry.get("size") is not None else None
        self.url = paths.get("stream" if kind_key == "scenes" else "image")
        extension = os.path.splitext(entry.get("basename") or "")[1].lower()
        self.extension = extension or (".mp4" if kind_key == "scenes" else ".jpg")

    def file_name(self, extension, prefix=""):
        title = self.title
        # A title taken from the file name already ends in an extension.
        if title.lower().endswith(self.extension):
            title = title[: -len(self.extension)]
        return prefix + safe_name(title, f" [{self.id}]{extension}")


class Cancelled(Exception):
    pass


class Job:
    """Makes the files for some targets on a worker thread, and reports the one to open.

    ``root`` is the server's cache folder. With ``as_set``, every target is also gathered into one folder.
    """

    def __init__(self, client, config, targets, root, as_set):
        self.client = client
        self.use_local = config["use_local_files"]
        self.path_map = parse_path_map(config["path_map"])
        self.stream = config["video_mode"] == "stream"
        self.targets = targets
        self.root = root
        self.as_set = as_set
        self.cancel = threading.Event()

    def run(self, progress):
        """Returns the path of the first file made, and the errors of the targets that could not be made."""
        if self.as_set:
            _empty_folder(self._set_folder())
        first, errors = None, []
        count = len(self.targets)
        for index, target in enumerate(self.targets):
            if self.cancel.is_set():
                raise Cancelled()
            label = f"{index + 1} of {count}" if self.as_set else target.title
            progress(label, index / count if self.as_set else None)
            prefix = f"{index + 1:04} " if self.as_set else ""
            try:
                path = self._make(target, prefix, label, progress)
            except (StashError, *NETWORK_ERRORS) as exc:
                errors.append(f"{target.title}: {exc}")
                continue
            first = first or path
        return first, errors

    def _make(self, target, prefix, label, progress):
        source = local_file(target.server_path, target.size, self.path_map) if self.use_local else None
        if source is None:
            if not target.url:
                raise StashError("the server gave no address for it")
            if self.stream and target.kind == "scenes":
                folder = self._set_folder() if self.as_set else self._item_folder(target)
                return self._write_stream(target, folder, prefix)
            folder = self._item_folder(target)
            source = os.path.join(folder, target.file_name(target.extension))
            self._download(target, source, label, progress)
        if not self.as_set:
            return source
        # A link gathers files into the set's folder without copying them.
        extension = os.path.splitext(source)[1]
        link = os.path.join(_make_folder(self._set_folder()), target.file_name(extension, prefix))
        os.symlink(source, link)
        return link

    def _item_folder(self, target):
        return os.path.join(self.root, "items", target.kind, safe_name(target.id, ""))

    def _set_folder(self):
        return os.path.join(self.root, "sets", self.targets[0].kind)

    def _write_stream(self, target, folder, prefix):
        """Writes a playlist that holds the stream's address. The player reads it by its content, not its
        name, and the video extension makes the viewer treat it as a video."""
        path = os.path.join(_make_folder(folder), target.file_name(".mp4", prefix))
        title = " ".join(target.title.split())
        text = f"#EXTM3U\n#EXTINF:-1,{title}\n{self.client.stream_url(target.url)}\n"
        # The address can hold the API key, so only the user may read the file.
        descriptor = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
        with os.fdopen(descriptor, "w", encoding="utf-8") as file:
            file.write(text)
        return path

    def _download(self, target, path, label, progress):
        try:
            if os.path.getsize(path) > 0 and (target.size is None or os.path.getsize(path) == target.size):
                return
        except OSError:
            pass
        _make_folder(os.path.dirname(path))
        partial = path + ".part"
        try:
            with self.client.open(self.client.media_url(target.url)) as response, open(partial, "wb") as file:
                length = response.headers.get("Content-Length")
                total = int(length) if length and length.isdigit() else target.size
                received, reported = 0, 0.0
                while True:
                    if self.cancel.is_set():
                        raise Cancelled()
                    chunk = response.read(CHUNK)
                    if not chunk:
                        break
                    file.write(chunk)
                    received += len(chunk)
                    if time.monotonic() - reported > 0.25:
                        reported = time.monotonic()
                        fraction = min(received / total, 1.0) if total else None
                        if self.as_set:
                            # The bar is for the whole set.
                            done = self.targets.index(target)
                            fraction = (done + (fraction or 0.0)) / len(self.targets)
                        progress(f"{label} ({format_size(received)})", fraction)
            if length and length.isdigit() and received != int(length):
                raise StashError("the download ended early")
            os.replace(partial, path)
        finally:
            if os.path.exists(partial):
                os.remove(partial)


def _make_folder(folder):
    os.makedirs(folder, mode=0o700, exist_ok=True)
    return folder


def _empty_folder(folder):
    """Removes the files and links of an earlier set. Links are removed, never what they point to."""
    try:
        entries = list(os.scandir(folder))
    except FileNotFoundError:
        return
    for entry in entries:
        if entry.is_symlink() or entry.is_file():
            os.remove(entry.path)


# -- thumbnails -----------------------------------------------------------


class Thumbnails:
    """Fetches and decodes thumbnails on a few threads. Textures are kept for the most recent URLs."""

    def __init__(self):
        self._queue = queue.Queue()
        self._cache = collections.OrderedDict()
        self._stopped = threading.Event()
        for _ in range(THUMBNAIL_WORKERS):
            threading.Thread(target=self._work, daemon=True).start()

    def load(self, client, url, image, wanted):
        """Shows the picture at ``url`` in ``image``. ``wanted`` says whether it is still needed."""
        url = client.media_url(url)
        texture = self._cache.get(url)
        if texture is not None:
            self._cache.move_to_end(url)
            image.set_from_paintable(texture)
            return
        self._queue.put((client, url, image, wanted))

    def stop(self):
        self._stopped.set()
        for _ in range(THUMBNAIL_WORKERS):
            self._queue.put(None)

    def _work(self):
        while True:
            job = self._queue.get()
            if job is None or self._stopped.is_set():
                return
            client, url, image, wanted = job
            if not wanted():
                continue
            try:
                with client.open(url) as response:
                    texture = _decode(response.read())
            except (StashError, *NETWORK_ERRORS, GLib.Error) as exc:
                # The tile keeps its placeholder icon.
                print(f"rsimgv: plugin {NAME}: no thumbnail: {exc}")
                continue
            rsimgv.ui.idle_add(lambda url=url, texture=texture, image=image, wanted=wanted:
                               self._show(url, texture, image, wanted))

    def _show(self, url, texture, image, wanted):
        if self._stopped.is_set():
            return
        self._cache[url] = texture
        while len(self._cache) > THUMBNAIL_CACHE:
            self._cache.popitem(last=False)
        if wanted():
            image.set_from_paintable(texture)


def _decode(data):
    """A texture of the picture, no larger than a tile needs on a high-density screen."""
    limit = THUMBNAIL_PIXELS * 2

    def shrink(loader, width, height):
        scale = min(1.0, limit / max(width, height, 1))
        loader.set_size(max(1, int(width * scale)), max(1, int(height * scale)))

    loader = GdkPixbuf.PixbufLoader()
    loader.connect("size-prepared", shrink)
    try:
        loader.write(data)
    finally:
        loader.close()
    pixbuf = loader.get_pixbuf()
    if pixbuf is None:
        raise OSError("the picture could not be decoded")
    return Gdk.Texture.new_for_pixbuf(pixbuf)


# -- the sidebar ----------------------------------------------------------


def _set_choices(dropdown, labels):
    """Gives a drop-down these choices. One that has them already is left alone, as it may be reporting a choice."""
    model = dropdown.get_model()
    if model is not None and [model.get_string(i) for i in range(model.get_n_items())] == labels:
        return
    dropdown.set_model(Gtk.StringList.new(labels))


class View:
    """One list in the browser: a kind, perhaps inside one item, with its search and order."""

    def __init__(self, kinds, kind, scope=None):
        self.kinds = kinds
        self.scope = scope  # (kind key, id, title), or None for the whole library
        self.search = ""
        self.choose(kind)

    def choose(self, kind):
        self.kind = kind
        _, self.sort, self.descending = KINDS[kind].sorts[0]
        # A gallery is read in the order of its files.
        if self.scope and self.scope[0] == "galleries":
            self.sort, self.descending = "path", False
        self.seed = random.randrange(10**7, 10**8)

    @property
    def title(self):
        return self.scope[2] if self.scope else "Library"


class Panel:
    def __init__(self):
        self.views = [View(ROOT_KINDS, "scenes")]
        self.items = []
        self.page = 0
        self.total = 0
        # Changes with each new list, so replies and thumbnails for an earlier one are dropped.
        self.token = 0
        self.loading = False
        self.loaded = False
        self.syncing = False

    @property
    def view(self):
        return self.views[-1]


class Plugin:
    def __init__(self):
        self._active = False
        self._config = dict(DEFAULTS)
        self._client = None
        self._client_error = None
        self._panels = {}
        self._thumbnails = None
        self._job = None
        self._shown = True
        self._layout_path = None
        self._cache_root = os.path.join(GLib.get_user_cache_dir(), "rsimgv", "stash")

    def activate(self, host):
        self._active = True
        config_path = rsimgv.host.config_path()
        directory = os.path.dirname(config_path)
        self._layout_path = os.path.join(directory, "layout.json")
        self._config = self._load_config(os.path.join(directory, "config.json"))
        self._shown = self._load_shown()
        self._thumbnails = Thumbnails()
        try:
            self._client = Client(self._config["server_url"], self._api_key(), self._config["timeout_seconds"])
            self._client_error = None
        except (StashError, OSError, UnicodeError) as exc:
            self._client, self._client_error = None, str(exc)

    def deactivate(self):
        # Work in flight cannot be joined safely. Its results are ignored once the plugin is inactive.
        self._active = False
        if self._job is not None:
            self._job.cancel.set()
            self._job = None
        if self._thumbnails is not None:
            self._thumbnails.stop()
        self._panels = {}

    # -- host callbacks --------------------------------------------------

    def invoke_action(self, action, context):
        if action == "toggle-browser":
            self._toggle()
        elif action == "clear-cache":
            error = self._clear_cache()
            if error:
                rsimgv.action_done({"error": error})
                return
        else:
            return
        rsimgv.action_done({"result": "ok"})

    def create_panel(self, panel_id, instance_id, container, context):
        if panel_id != "browser":
            return
        panel = Panel()
        panel.container = container
        self._build(panel)
        self._panels[instance_id] = panel
        container.set_vexpand(True)
        container.set_visible(self._shown)
        container.connect("notify::visible", self._visibility_changed, panel)
        if self._shown:
            self._reload(panel)

    def panel_destroyed(self, panel_id, instance_id):
        panel = self._panels.pop(instance_id, None)
        if panel is not None:
            panel.token += 1

    # -- showing the sidebar ---------------------------------------------

    def _toggle(self):
        try:
            rsimgv.host.call("view.info")
            viewing = True
        except RuntimeError:
            viewing = False
        if viewing:
            # The sidebar is part of the browse view, so go back to it.
            try:
                rsimgv.host.call("actions.run", {"name": "win.toggle-viewer"})
            except RuntimeError as exc:
                self._warn(f"cannot leave the viewer: {exc}")
        show = viewing or not any(panel.container.get_visible() for panel in self._panels.values())
        for panel in self._panels.values():
            panel.container.set_visible(show)

    def _visibility_changed(self, container, _property, panel):
        if not self._active:
            return
        shown = container.get_visible()
        if shown and not panel.loaded and not panel.loading:
            self._reload(panel)
        if shown != self._shown:
            self._shown = shown
            self._save_shown()

    # -- building --------------------------------------------------------

    def _build(self, panel):
        panel.back = Gtk.Button.new_from_icon_name("go-previous-symbolic")
        panel.back.set_tooltip_text("Back")
        panel.back.add_css_class("flat")
        panel.back.connect("clicked", lambda _: self._back(panel))
        panel.title = Gtk.Label(xalign=0.0, hexpand=True)
        panel.title.set_ellipsize(Pango.EllipsizeMode.END)
        panel.title.add_css_class("heading")
        refresh = Gtk.Button.new_from_icon_name("view-refresh-symbolic")
        refresh.set_tooltip_text("Reload this list")
        refresh.add_css_class("flat")
        refresh.connect("clicked", lambda _: self._reload(panel))
        header = Gtk.Box(spacing=4)
        for child in (panel.back, panel.title, refresh):
            header.append(child)

        panel.kind = Gtk.DropDown(hexpand=True)
        panel.kind.connect("notify::selected", lambda *_: self._kind_chosen(panel))
        panel.sort = Gtk.DropDown(hexpand=True)
        panel.sort.connect("notify::selected", lambda *_: self._sort_chosen(panel))
        panel.direction = Gtk.Button()
        panel.direction.connect("clicked", lambda _: self._reverse(panel))
        choices = Gtk.Box(spacing=4)
        for child in (panel.kind, panel.sort, panel.direction):
            choices.append(child)

        panel.search = Gtk.SearchEntry()
        panel.search.set_placeholder_text("Search…")
        panel.search.set_search_delay(400)
        panel.search.connect("search-changed", lambda _: self._searched(panel))

        panel.grid = Gtk.FlowBox(valign=Gtk.Align.START, homogeneous=True)
        panel.grid.set_selection_mode(Gtk.SelectionMode.SINGLE)
        panel.grid.set_min_children_per_line(1)
        panel.grid.set_max_children_per_line(8)
        panel.grid.set_column_spacing(4)
        panel.grid.set_row_spacing(4)
        panel.grid.connect("child-activated", lambda _, child: self._activated(panel, child.get_index()))
        panel.status = Gtk.Label(wrap=True, justify=Gtk.Justification.CENTER)
        panel.status.add_css_class("dim-label")
        panel.more = Gtk.Button(label="Load more", halign=Gtk.Align.CENTER)
        panel.more.connect("clicked", lambda _: self._load_page(panel))
        content = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=8)
        for child in (panel.grid, panel.status, panel.more):
            content.append(child)
        scroller = Gtk.ScrolledWindow(vexpand=True)
        scroller.set_policy(Gtk.PolicyType.NEVER, Gtk.PolicyType.AUTOMATIC)
        scroller.set_child(content)
        scroller.connect("edge-reached", lambda _, edge: self._edge(panel, edge))
        panel.scroller = scroller

        panel.open_all = Gtk.Button(label="Open all as folder")
        panel.open_all.set_tooltip_text(
            "Gather the items listed here into a folder, so the viewer can step through them"
        )
        panel.open_all.connect("clicked", lambda _: self._open_all(panel))

        panel.progress = Gtk.ProgressBar(hexpand=True, valign=Gtk.Align.CENTER, show_text=True)
        panel.progress.set_ellipsize(Pango.EllipsizeMode.MIDDLE)
        cancel = Gtk.Button.new_from_icon_name("process-stop-symbolic")
        cancel.set_tooltip_text("Cancel")
        cancel.add_css_class("flat")
        cancel.connect("clicked", lambda _: self._cancel_job())
        panel.job_row = Gtk.Box(spacing=4, visible=False)
        panel.job_row.append(panel.progress)
        panel.job_row.append(cancel)

        box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=6, vexpand=True)
        for margin in ("top", "bottom", "start", "end"):
            getattr(box, f"set_margin_{margin}")(6)
        for child in (header, choices, panel.search, scroller, panel.open_all, panel.job_row):
            box.append(child)
        panel.container.append(box)
        self._sync_controls(panel)

    def _sync_controls(self, panel):
        """Makes the controls show the current view without taking the change for a choice."""
        view = panel.view
        panel.syncing = True
        panel.back.set_sensitive(len(panel.views) > 1)
        panel.title.set_label(view.title)
        panel.title.set_tooltip_text(view.title)
        _set_choices(panel.kind, [KINDS[key].label for key in view.kinds])
        panel.kind.set_selected(view.kinds.index(view.kind))
        sorts = KINDS[view.kind].sorts
        _set_choices(panel.sort, [label for label, _, _ in sorts])
        panel.sort.set_selected(next((i for i, sort in enumerate(sorts) if sort[1] == view.sort), 0))
        panel.direction.set_icon_name(
            "view-sort-descending-symbolic" if view.descending else "view-sort-ascending-symbolic"
        )
        panel.direction.set_tooltip_text("Descending" if view.descending else "Ascending")
        panel.direction.set_sensitive(view.sort != "random")
        panel.search.set_text(view.search)
        panel.open_all.set_visible(view.kind in ("scenes", "images"))
        panel.syncing = False

    # -- choices ---------------------------------------------------------

    def _kind_chosen(self, panel):
        index = panel.kind.get_selected()
        if panel.syncing or index >= len(panel.view.kinds) or panel.view.kinds[index] == panel.view.kind:
            return
        panel.view.choose(panel.view.kinds[index])
        self._sync_controls(panel)
        self._reload(panel)

    def _sort_chosen(self, panel):
        sorts = KINDS[panel.view.kind].sorts
        index = panel.sort.get_selected()
        if panel.syncing or index >= len(sorts) or sorts[index][1] == panel.view.sort:
            return
        _, panel.view.sort, panel.view.descending = sorts[index]
        panel.view.seed = random.randrange(10**7, 10**8)
        self._sync_controls(panel)
        self._reload(panel)

    def _reverse(self, panel):
        panel.view.descending = not panel.view.descending
        self._sync_controls(panel)
        self._reload(panel)

    def _searched(self, panel):
        text = panel.search.get_text().strip()
        if panel.syncing or text == panel.view.search:
            return
        panel.view.search = text
        self._reload(panel)

    def _back(self, panel):
        if len(panel.views) > 1:
            panel.views.pop()
            self._sync_controls(panel)
            self._reload(panel)

    def _edge(self, panel, edge):
        # After a failure, only the button retries, so scrolling cannot repeat a failing request.
        if edge == Gtk.PositionType.BOTTOM and panel.more.get_visible() and not panel.status.get_visible():
            self._load_page(panel)

    # -- loading ---------------------------------------------------------

    def _reload(self, panel):
        panel.token += 1
        panel.items = []
        panel.page = 0
        panel.total = 0
        panel.loading = False
        panel.loaded = False
        panel.grid.remove_all()
        panel.scroller.get_vadjustment().set_value(0)
        self._load_page(panel)

    def _load_page(self, panel):
        if panel.loading:
            return
        if self._client is None:
            self._show_status(panel, self._client_error)
            return
        panel.loading = True
        panel.open_all.set_sensitive(bool(panel.items))
        self._show_status(panel, "Loading…")
        client, view, page = self._client, panel.view, panel.page + 1
        token, size = panel.token, self._config["page_size"]
        kind = KINDS[view.kind]

        def work():
            items, total, error = [], 0, None
            try:
                items, total = client.find(kind, view, page, size)
            except StashError as exc:
                error = str(exc)
            except (AttributeError, KeyError, TypeError, ValueError) as exc:
                error = f"the server sent an unexpected reply ({exc})"
            rsimgv.ui.idle_add(lambda: self._loaded(panel, token, view.kind, items, total, error))

        threading.Thread(target=work, daemon=True).start()

    def _loaded(self, panel, token, kind_key, items, total, error):
        if not self._active or token != panel.token:
            return
        panel.loading = False
        if error is not None:
            self._show_status(panel, error)
            panel.more.set_label("Try again")
            panel.more.set_visible(True)
            return
        panel.loaded = True
        panel.page += 1
        panel.total = total
        for item in items:
            panel.items.append(item)
            panel.grid.append(self._tile(panel, token, kind_key, item))
        panel.status.set_visible(False)
        if not panel.items:
            self._show_status(panel, "Nothing found.")
        panel.more.set_label(f"Load more ({len(panel.items)} of {total})")
        panel.more.set_visible(bool(items) and len(panel.items) < total)
        panel.open_all.set_sensitive(bool(panel.items))

    @staticmethod
    def _show_status(panel, text):
        panel.status.set_label(text)
        panel.status.set_visible(True)
        panel.more.set_visible(False)
        panel.open_all.set_sensitive(bool(panel.items))

    def _tile(self, panel, token, kind_key, item):
        image = Gtk.Image.new_from_icon_name(
            "video-x-generic-symbolic" if kind_key == "scenes" else "image-x-generic-symbolic"
        )
        image.set_pixel_size(THUMBNAIL_PIXELS)
        title = Gtk.Label(label=title_of(kind_key, item), max_width_chars=16)
        title.set_ellipsize(Pango.EllipsizeMode.END)
        subtitle = Gtk.Label(label=subtitle_of(kind_key, item), max_width_chars=16)
        subtitle.set_ellipsize(Pango.EllipsizeMode.END)
        subtitle.add_css_class("caption")
        subtitle.add_css_class("dim-label")
        box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=2)
        for child in (image, title, subtitle):
            box.append(child)
        box.set_tooltip_text(tooltip_of(kind_key, item))
        url = thumbnail_of(kind_key, item)
        if url:
            self._thumbnails.load(self._client, url, image, lambda: panel.token == token)
        return box

    # -- opening ---------------------------------------------------------

    def _activated(self, panel, index):
        if not 0 <= index < len(panel.items):
            return
        view, item = panel.view, panel.items[index]
        if view.kind in SCOPED_KINDS:
            kinds = SCOPED_KINDS[view.kind]
            scope = (view.kind, str(item["id"]), title_of(view.kind, item))
            panel.views.append(View(kinds, kinds[0], scope))
            self._sync_controls(panel)
            self._reload(panel)
            return
        self._start_job([Target(view.kind, item)], as_set=False)

    def _open_all(self, panel):
        view = panel.view
        if view.kind not in ("scenes", "images") or not panel.items:
            return
        self._start_job([Target(view.kind, item) for item in panel.items], as_set=True)

    def _server_cache(self):
        # Ids are only unique to one server.
        digest = hashlib.sha256(self._client.url.encode("utf-8")).hexdigest()[:12]
        return os.path.join(self._cache_root, digest)

    def _start_job(self, targets, as_set):
        if self._job is not None:
            rsimgv.notify(f"{NAME}: wait for the current item, or cancel it.", seconds=3)
            return
        job = Job(self._client, self._config, targets, self._server_cache(), as_set)
        self._job = job

        def progress(label, fraction):
            rsimgv.ui.idle_add(lambda: self._job_progress(job, label, fraction))

        def work():
            path, errors = None, []
            try:
                path, errors = job.run(progress)
            except Cancelled:
                pass
            except Exception as exc:  # The job must always be reported, or no other could start.
                errors = [str(exc)]
            rsimgv.ui.idle_add(lambda: self._job_done(job, path, errors))

        threading.Thread(target=work, daemon=True).start()

    def _job_progress(self, job, label, fraction):
        if not self._active or job is not self._job:
            return
        for panel in self._panels.values():
            panel.job_row.set_visible(True)
            panel.progress.set_text(label)
            if fraction is None:
                panel.progress.pulse()
            else:
                panel.progress.set_fraction(fraction)

    def _job_done(self, job, path, errors):
        if not self._active or job is not self._job:
            return
        self._job = None
        for panel in self._panels.values():
            panel.job_row.set_visible(False)
        if job.cancel.is_set():
            return
        if errors:
            more = f" (and {len(errors) - 1} more)" if len(errors) > 1 else ""
            rsimgv.notify(f"{NAME}: {errors[0]}{more}", level="error", seconds=10)
        if path:
            self._open_in_viewer(path)

    def _cancel_job(self):
        if self._job is not None:
            self._job.cancel.set()
        for panel in self._panels.values():
            panel.progress.set_text("Cancelling…")

    def _open_in_viewer(self, path):
        """Goes to the file's folder, then opens the file once the folder has listed it."""
        folder, name = os.path.split(path)
        try:
            rsimgv.host.call("view.info")
            viewing = True
        except RuntimeError:
            viewing = False
        try:
            if viewing:
                # Back to the browse view, so the folder can change under it.
                rsimgv.host.call("actions.run", {"name": "win.toggle-viewer"})
            if rsimgv.host.call("window.info").get("current_path") != folder:
                rsimgv.host.call("navigate.to", {"path": folder})
        except RuntimeError as exc:
            rsimgv.notify(f"{NAME}: cannot open {name}: {exc}", level="error", seconds=6)
            return
        attempts = [50]

        def select():
            if not self._active:
                return False
            try:
                if rsimgv.host.call("window.info").get("current_path") != folder:
                    return False  # The user has gone elsewhere.
                rsimgv.host.call("files.select", {"file": name})
                rsimgv.host.call("actions.run", {"name": "browse.open"})
                return False
            except RuntimeError as exc:
                attempts[0] -= 1
                if attempts[0] > 0:
                    return True
                rsimgv.notify(f"{NAME}: cannot open {name}: {exc}", level="warning", seconds=6)
                return False

        GLib.timeout_add(100, select)

    # -- cache and configuration -----------------------------------------

    def _clear_cache(self):
        """Deletes the cache. Returns what went wrong, or None."""
        if self._job is not None:
            error = "wait for the current item, or cancel it, before clearing the cache"
        else:
            try:
                shutil.rmtree(self._cache_root)
                error = None
            except FileNotFoundError:
                error = None
            except OSError as exc:
                error = f"cannot clear the cache: {exc}"
        if error:
            self._warn(error)
        else:
            rsimgv.notify(f"{NAME}: the cache is cleared.", seconds=3)
        return error

    def _api_key(self):
        key = os.environ.get(self._config["api_key_env"], "").strip()
        path = self._config["api_key_file"].strip()
        if not key and path:
            with open(os.path.expanduser(path), "r", encoding="utf-8") as file:
                key = file.read().strip()
        return key

    def _load_shown(self):
        try:
            with open(self._layout_path, "r", encoding="utf-8") as file:
                return json.load(file).get("shown") is not False
        except FileNotFoundError:
            return True
        except (OSError, ValueError, AttributeError) as exc:
            self._warn(f"cannot read {self._layout_path}: {exc}")
            return True

    def _save_shown(self):
        try:
            with open(self._layout_path, "w", encoding="utf-8") as file:
                json.dump({"shown": self._shown}, file)
        except OSError as exc:
            self._warn(f"cannot save {self._layout_path}: {exc}")

    def _load_config(self, path):
        config = dict(DEFAULTS)
        try:
            with open(path, "r", encoding="utf-8") as file:
                loaded = json.load(file)
            if isinstance(loaded, dict):
                config.update({key: value for key, value in loaded.items() if key in DEFAULTS})
        except FileNotFoundError:
            pass
        except (OSError, ValueError) as exc:
            self._warn(f"cannot read {path}: {exc}")
        for key, default in DEFAULTS.items():
            value = config[key]
            if isinstance(default, bool):
                config[key] = bool(value)
            elif isinstance(default, int):
                low, high = LIMITS[key]
                try:
                    config[key] = max(low, min(high, int(value)))
                except (TypeError, ValueError):
                    config[key] = default
            else:
                config[key] = str(value)
        if config["video_mode"] not in ("stream", "download"):
            config["video_mode"] = "stream"
        return config

    @staticmethod
    def _warn(message):
        """Logs a problem, and shows it if a window is open to show it in."""
        rsimgv.host.log("warning", f"{NAME}: {message}")
        try:
            rsimgv.notify(f"{NAME}: {message}", level="warning", seconds=8)
        except RuntimeError:
            pass
