"""MCP Server: control rsimgv from MCP clients.

The plugin serves the Model Context Protocol (streamable HTTP transport, JSON
responses). Tools are small handlers over the host methods the IPC socket offers
and over the keybound actions. HTTP requests are handled on worker threads; every
host call is queued to the GTK main thread with ``rsimgv.ui.idle_add``.

The tool list is catalogued, with what is left out and why, in TOOLS.md.
"""

import hmac
import ipaddress
import json
import mimetypes
import os
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import urlsplit

import rsimgv

PROTOCOL_VERSIONS = ("2025-06-18", "2025-03-26", "2024-11-05")
CALL_TIMEOUT = 130  # a little over the host's 120 s wait for plugin actions
MAX_BODY = 1_000_000
MAX_THUMBNAILS = 12
MAX_METADATA_PATHS = 50
MAX_PLAYLIST_PATHS = 200
MAX_STEPS = 20
LOCAL_HOSTS = {"127.0.0.1", "localhost", "::1"}
DEFAULTS = {"port": 8765, "bind_address": "127.0.0.1", "token": "", "read_only": False,
            "allow_raw_methods": False}


class _ToolError(Exception):
    """A failure the model should see as a tool result, not a protocol error."""


# Actions and settings that stay out of reach of MCP clients; see TOOLS.md for the reasons.
EXCLUDED_ACTIONS = frozenset({
    "app.quit", "win.notify",
    # Dialogs and modal editors that wait for a person at the desktop.
    "win.settings", "win.settings-option", "nav.open-folder", "nav.edit-location", "nav.bookmark",
    "playlist.load", "playlist.save", "playlist.clear", "browse.properties", "win.toggle-keybinds",
    "item.edit-tags", "item.edit-performers", "item.edit-properties",
    # Clearing a cache asks first, then deletes; it is not a thing to do on a model's say-so.
    "cache.clear-thumbnails", "cache.clear-frames", "cache.clear-durations", "cache.clear-copies", "cache.clear-all",
    # Needs the script its binding names; a remote call has no binding to take it from, and the host does not run it.
    "script",
    # Need a pointer or a drag.
    "browse.show-tooltip", "video.edit-crop",
    # Keyboard cursor, marking and search, which depend on focus; select_file is the reliable route.
    "cursor.toggle-mark", "cursor.select-all", "search.toggle", "search.focus",
    "playlist.move", "playlist.remove-selected", "win.focus",
    # Layout chrome.
    "win.toggle-sidebar", "win.toggle-filesystem", "win.toggle-bookmarks", "win.toggle-playlist",
    "win.playlist-detach", "view.pin", "view.toggle-thumbnail-bar", "view.toggle-thumbnail-bar-pin",
    "view.toggle-thumbnail-bar-overlay", "view.toggle-status-bar",
    # The names the excluded actions had before the actions were regrouped, which rsimgv still runs.
    "win.settings-keybindings", "win.open-folder", "win.edit-location", "win.bookmark-folder",
    "win.playlist-load", "win.playlist-save", "win.playlist-clear",
    "image.zoom-in-at-pointer", "image.zoom-out-at-pointer",
    "browse.first", "browse.last", "browse.select-all", "browse.toggle-mark", "browse.toggle-search", "browse.open",
})
EXCLUDED_ACTION_PREFIXES = (
    "cursor.", "tree.",
    "browse.cursor-", "browse.keep-", "browse.extend-", "playlist.cursor-", "playlist.extend-", "playlist.move-",
    "playlist.select-", "playlist.toggle-search", "playlist.focus-search", "win.focus-",
)
# Choices of an action that stay out of reach while the action itself does not: zooming at the pointer needs one.
EXCLUDED_TARGETS = frozenset({("zoom.in", "pointer"), ("zoom.out", "pointer")})
EXCLUDED_SETTING_PREFIXES = ("plugins.",)


def _action_excluded(name, target=None):
    return name in EXCLUDED_ACTIONS or name.startswith(EXCLUDED_ACTION_PREFIXES) or (name, target) in EXCLUDED_TARGETS


def _setting_excluded(key):
    return str(key).startswith(EXCLUDED_SETTING_PREFIXES)


# Tool registry ---------------------------------------------------------------

TOOLS = {}


class Tool:
    def __init__(self, name, title, description, schema, handler, read_only, destructive, idempotent, raw):
        self.name = name
        self.title = title
        self.description = description
        self.schema = schema
        self.handler = handler
        self.read_only = read_only
        self.destructive = destructive
        self.idempotent = idempotent
        self.raw = raw

    def listing(self):
        annotations = {"title": self.title, "readOnlyHint": self.read_only, "openWorldHint": False}
        if not self.read_only:
            annotations["destructiveHint"] = self.destructive
            annotations["idempotentHint"] = self.idempotent
        return {"name": self.name, "title": self.title, "description": self.description,
                "inputSchema": self.schema, "annotations": annotations}


def tool(name, title, description, properties=None, required=(), *, read_only=False, destructive=False,
         idempotent=False, raw=False):
    """Registers a handler. Annotations follow the MCP hints; read_only mode hides every tool without readOnlyHint."""
    schema = {"type": "object", "properties": properties or {}}
    if required:
        schema["required"] = list(required)

    def register(handler):
        TOOLS[name] = Tool(name, title, description, schema, handler, read_only, destructive, idempotent, raw)
        return handler
    return register


class Blocks(list):
    """A result made of MCP content blocks (text and images) rather than one JSON object."""


def _text(value):
    return {"type": "text", "text": json.dumps(value, indent=2)}


def _render(result):
    if isinstance(result, Blocks):
        return {"content": list(result)}
    return {"content": [_text(result)], "structuredContent": result}


# Argument helpers ---------------------------------------------------------------

def _string(args, key, required=True):
    value = args.get(key)
    if value is None:
        if required:
            raise _ToolError(f"{key} is required")
        return None
    if not isinstance(value, str) or not value:
        raise _ToolError(f"{key} must be a non-empty string")
    return value


def _integer(args, key, default=None, minimum=None, maximum=None):
    value = args.get(key)
    if value is None:
        return default
    if isinstance(value, bool) or not isinstance(value, int):
        raise _ToolError(f"{key} must be a whole number")
    if (minimum is not None and value < minimum) or (maximum is not None and value > maximum):
        raise _ToolError(f"{key} must be between {minimum} and {maximum}")
    return value


def _number(args, key, required=False):
    value = args.get(key)
    if value is None:
        if required:
            raise _ToolError(f"{key} is required")
        return None
    if isinstance(value, bool) or not isinstance(value, (int, float)):
        raise _ToolError(f"{key} must be a number")
    return value


def _boolean(args, key, default=False):
    value = args.get(key)
    if value is None:
        return default
    if not isinstance(value, bool):
        raise _ToolError(f"{key} must be true or false")
    return value


def _choice(args, key, choices, required=True):
    value = args.get(key)
    if value is None and not required:
        return None
    if value not in choices:
        raise _ToolError(f"{key} must be one of: {', '.join(choices)}")
    return value


def _pick(args, keys):
    return {key: args[key] for key in keys if args.get(key) is not None}


def _paths(args, limit):
    paths = args.get("paths")
    if not isinstance(paths, list) or not paths or not all(isinstance(path, str) and path for path in paths):
        raise _ToolError("paths must be a non-empty list of paths")
    if len(paths) > limit:
        raise _ToolError(f"at most {limit} paths per call")
    return paths


# Host access ---------------------------------------------------------------------

def host_call(method, params=None):
    """Runs a host method on the GTK main thread and waits for its result."""
    if not isinstance(method, str) or not method:
        raise _ToolError("method must be a non-empty string")
    done = threading.Event()
    outcome = {}

    def run():
        try:
            outcome["result"] = rsimgv.host.call(method, params or {})
        except Exception as exc:
            outcome["error"] = str(exc)
        done.set()
        return False

    rsimgv.ui.idle_add(run)
    if not done.wait(CALL_TIMEOUT):
        raise _ToolError(f"{method} timed out")
    if "error" in outcome:
        raise _ToolError(outcome["error"])
    return outcome["result"]


def _try(method, params=None):
    """The host method's result, or None when it fails (for example, view.info with no viewer open)."""
    try:
        return host_call(method, params)
    except _ToolError:
        return None


def run_action(name, value=None, target=None, context=None):
    if _action_excluded(name, target):
        raise _ToolError(f"{name} is not available over MCP")
    params = {"name": name}
    if value is not None:
        params["value"] = value
    if target is not None:
        params["target"] = target
    if context is not None:
        params["context"] = context
    result = host_call("actions.run", params)
    return {"ran": name, **({"result": result} if result else {})}


def _current_path():
    return (_try("window.info") or {}).get("current_path")


# Schema fragments ----------------------------------------------------------------

_STR = {"type": "string"}
_INT = {"type": "integer"}


def _enum(values, description=None):
    schema = {"type": "string", "enum": list(values)}
    if description:
        schema["description"] = description
    return schema


_FORMAT = {"type": "string", "enum": ["png", "jpeg"], "default": "png",
           "description": "Image format. jpeg is much smaller than png."}
_QUALITY = {"type": "integer", "minimum": 1, "maximum": 100, "default": 85,
            "description": "Quality for jpeg; ignored for png."}
_MAX_SIZE = {"type": "integer", "minimum": 1, "maximum": 8192,
             "description": "Longest side in pixels. Larger pictures are shrunk, smaller ones are not enlarged."}
_CROP = {"type": "object", "description": "Region to keep, as fractions from 0 to 1 of the full picture, "
         "measured from its top left. Applied before max_size.",
         "properties": {"x": {"type": "number", "minimum": 0, "exclusiveMaximum": 1},
                        "y": {"type": "number", "minimum": 0, "exclusiveMaximum": 1},
                        "width": {"type": "number", "exclusiveMinimum": 0, "maximum": 1},
                        "height": {"type": "number", "exclusiveMinimum": 0, "maximum": 1}},
         "required": ["x", "y", "width", "height"]}
_LIMIT = {"type": "integer", "minimum": 1, "maximum": 500, "default": 100}
_OFFSET = {"type": "integer", "minimum": 0, "default": 0}


# Observe -------------------------------------------------------------------------

@tool("get_status", "Get status",
      "Orient yourself in one call: the folder shown, the selected file, the tab, and whether the viewer is open "
      "with what it shows.", read_only=True)
def get_status(args):
    window = host_call("window.info")
    tab = _try("tabs.current") or {}
    selected = _try("files.selected") or {}
    viewer = _try("view.info")
    return {"folder": window.get("current_path"), "selected_file": selected.get("name"),
            "selected_index": selected.get("index"), "tab": tab, "show_sidebar": window.get("show_sidebar"),
            "playlist_shown": window.get("playlist_shown"),
            "viewer_open": viewer is not None, "viewer": viewer}


@tool("view_info", "Describe the viewed item",
      "Describe the picture or video in the viewer: directory, filename, size, mime_type, whether it is a favourite, "
      "and its state: playing, position, duration, fps, speed, volume (percent), muted, repeat, slideshow, rotation, "
      "mirrored, zoom, fit. Fields that do not apply are null. Fails when the viewer is not open.", read_only=True)
def view_info(args):
    return host_call("view.info")


@tool("view_screenshot", "Capture the viewer",
      "Capture the picture or video frame the viewer shows, as an image. Use max_size to keep it small and crop "
      "to look closely at one region. With info, the text also holds what view_info reports for the item.",
      {"format": _FORMAT, "quality": _QUALITY, "max_size": _MAX_SIZE, "crop": _CROP,
       "info": {"type": "boolean", "default": False,
                "description": "Also return view_info's result under the key info."}}, read_only=True)
def view_screenshot(args):
    want_info = _boolean(args, "info")
    result = host_call("view.screenshot", _pick(args, ("format", "quality", "max_size", "crop")))
    if not result.get("data"):
        raise _ToolError("the viewer has no picture to capture")
    details = {key: result.get(key) for key in ("format", "width", "height", "source_width", "source_height")}
    if want_info:
        details["info"] = _try("view.info")
    return Blocks([
        {"type": "image", "data": result["data"], "mimeType": result.get("mime_type", "image/png")},
        _text(details),
    ])


@tool("get_thumbnails", "Get thumbnails",
      "Get the thumbnail images rsimgv has already made for files. A file without one is reported as missing; "
      "open its folder in rsimgv so thumbnails are made. The size is the largest cached thumbnail not above "
      "max_size.",
      {"paths": {"type": "array", "items": _STR, "minItems": 1, "maxItems": MAX_THUMBNAILS},
       "max_size": {"type": "integer", "minimum": 1, "maximum": 2048, "default": 256},
       "format": _FORMAT, "quality": _QUALITY}, ["paths"], read_only=True)
def get_thumbnails(args):
    params = _pick(args, ("max_size", "format", "quality"))
    params["paths"] = _paths(args, MAX_THUMBNAILS)
    blocks, found, missing = [], [], []
    for item in host_call("thumbnails.get", params).get("thumbnails", []):
        if item.get("data"):
            blocks.append({"type": "image", "data": item["data"], "mimeType": item.get("mime_type", "image/png")})
            found.append({key: item.get(key) for key in ("path", "size", "width", "height", "format")})
        else:
            missing.append(item.get("path"))
    # The text lists the images in the order they follow it.
    return Blocks([_text({"images": found, "missing": missing})] + blocks)


@tool("get_file_info", "Get file information",
      "Size, type, whether it is a favourite and media details (dimensions, duration, codec) for files. media_pending means the file has "
      "been queued: ask again shortly.",
      {"paths": {"type": "array", "items": _STR, "minItems": 1, "maxItems": MAX_METADATA_PATHS}},
      ["paths"], read_only=True)
def get_file_info(args):
    result = host_call("metadata.get", {"paths": _paths(args, MAX_METADATA_PATHS)})
    return {"files": result.get("metadata", [])}


@tool("get_file_state", "Get saved file state",
      "The state rsimgv saved for a file, such as where a video was left.", {"path": _STR}, ["path"],
      read_only=True)
def get_file_state(args):
    return host_call("files.state", {"path": _string(args, "path")})


@tool("list_favourites", "List favourites",
      "The files marked as favourites, which show a red heart in the browse view. Also available as the "
      "favourites:/// folder.", read_only=True)
def list_favourites(args):
    return host_call("favourites.list")


@tool("get_favourites", "Get favourites",
      "Whether each of the given files is a favourite or not, in the order given. Lighter than get_file_info, "
      "which also reads each file's metadata.",
      {"paths": {"type": "array", "items": _STR, "minItems": 1, "maxItems": MAX_METADATA_PATHS}},
      ["paths"], read_only=True)
def get_favourites(args):
    return host_call("favourites.get", {"paths": _paths(args, MAX_METADATA_PATHS)})


@tool("set_favourite", "Set favourites",
      "Make files favourites, or take them back. Leave favourite out to toggle each file.",
      {"paths": {"type": "array", "items": _STR, "minItems": 1, "maxItems": MAX_METADATA_PATHS},
       "favourite": {"type": "boolean"}},
      ["paths"], idempotent=True)
def set_favourite(args):
    params = {"paths": _paths(args, MAX_METADATA_PATHS)}
    if "favourite" in args:
        params["favourite"] = bool(args["favourite"])
    return host_call("favourites.set", params)


@tool("get_history", "Get viewing history",
      "What rsimgv keeps of how a file has been watched, by its content hash: rating (1 to 100, or null when "
      "unrated), views, watched_seconds, plays (the time in seconds since the Unix epoch of each counted view), "
      "and for a video heat: the seconds played in each part of its length, and heat_part_seconds, how long each "
      "part is. Views and watched time count only visits that watched at least a quarter of a part.",
      {"path": _STR}, ["path"], read_only=True)
def get_history(args):
    return host_call("history.get", {"path": _string(args, "path")})


@tool("list_history", "List viewing history",
      "The viewing history of every file rsimgv has watched, newest first, most of what get_history reports but "
      "without the heat. query keeps only paths containing it. A file that was rated but never watched is not "
      "here, as it has no path on record.",
      {"query": {"type": "string", "description": "Keep paths containing this text, ignoring case."},
       "limit": _LIMIT, "offset": _OFFSET}, read_only=True)
def list_history(args):
    query = (_string(args, "query", required=False) or "").lower()
    limit = _integer(args, "limit", 100, 1, 500)
    offset = _integer(args, "offset", 0, 0)
    history = host_call("history.list").get("history", [])
    if query:
        history = [entry for entry in history if query in (entry.get("path") or "").lower()]
    return {"total": len(history), "offset": offset, "history": history[offset:offset + limit]}


# Browse and select ----------------------------------------------------------------

def _is_media(name):
    kind = (mimetypes.guess_type(name)[0] or "")
    return kind.startswith(("image/", "video/"))


@tool("list_files", "List files",
      "List the items the current tab shows, in its order, or a folder's contents from disk when path is given. "
      "media_only keeps pictures and videos (by file extension) and leaves out folders.",
      {"path": _STR, "query": {"type": "string", "description": "Keep names containing this text, ignoring case."},
       "media_only": {"type": "boolean", "default": False}, "limit": _LIMIT, "offset": _OFFSET}, read_only=True)
def list_files(args):
    path = _string(args, "path", required=False)
    query = (_string(args, "query", required=False) or "").lower()
    media_only = _boolean(args, "media_only")
    limit = _integer(args, "limit", 100, 1, 500)
    offset = _integer(args, "offset", 0, 0)
    listed = host_call("files.list", {"path": path} if path else {}).get("files", {})
    files = [{"name": name, **info} for name, info in listed.items()
             if query in name.lower() and (not media_only or (not info.get("is_dir") and _is_media(name)))]
    return {"path": path or _current_path(), "total": len(files), "offset": offset,
            "files": files[offset:offset + limit]}


@tool("search_files", "Search files",
      "Find files by name or attribute in a folder (the one shown by default). The query is the search bar's: "
      "keywords match part of a name, \"quotes\" match a whole name or type, and comparisons look like size>10M, "
      "modified>=2024-01-31, type=video/mp4, width>=1920, height<1080, fps=30, duration>1:30. All must match. "
      "width, height, fps and duration are known only for files rsimgv has read; metadata_pending counts the "
      "others, so repeat the search shortly if it is above 0.",
      {"query": _STR, "path": _STR, "recursive": {"type": "boolean", "default": False},
       "limit": {"type": "integer", "minimum": 1, "maximum": 1000, "default": 100}}, ["query"], read_only=True)
def search_files(args):
    params = {"query": _string(args, "query"), "recursive": _boolean(args, "recursive")}
    path = _string(args, "path", required=False)
    if path:
        params["path"] = path
    limit = _integer(args, "limit", None, 1, 1000)
    if limit:
        params["limit"] = limit
    return host_call("files.search", params)


@tool("get_marked_files", "Get marked files",
      "The items marked in the current tab's browse view, for actions that apply to the marked items.",
      read_only=True)
def get_marked_files(args):
    return host_call("files.marked")


def _browse_item_paths():
    listed = host_call("files.list").get("files", {})
    return [info.get("path") for info in listed.values()]


def _set_browse_marks(paths):
    return host_call("files.set_marked", {"paths": paths}).get("marked", [])


@tool("select_all", "Select all items",
      "Mark every item in the current tab's browse view. The cursor does not move. Use get_marked_files to "
      "read the marks afterwards.",
      idempotent=True)
def select_all(args):
    paths = _browse_item_paths()
    return {"selected": _set_browse_marks(paths), "total": len(paths)}


@tool("select_none", "Select no items",
      "Unmark every item in the current tab's browse view. The cursor does not move.",
      idempotent=True)
def select_none(args):
    paths = _browse_item_paths()
    return {"selected": _set_browse_marks([]), "total": len(paths)}


@tool("select_range", "Select a range of items",
      "Mark the items from start to end in the current tab's browse view, in either order. Positions are "
      "0-based in the order list_files shows them; a negative position counts back from the end. By default "
      "the range replaces the marks there were; with add, it is added to them. The cursor does not move.",
      {"start": _INT, "end": _INT,
       "add": {"type": "boolean", "default": False,
               "description": "Add the range to the items already marked instead of replacing them."}},
      ["start", "end"], idempotent=True)
def select_range(args):
    start, end = _integer(args, "start"), _integer(args, "end")
    if start is None or end is None:
        raise _ToolError("start and end are required")
    paths = _browse_item_paths()
    total = len(paths)

    def resolve(index):
        resolved = index + total if index < 0 else index
        if not 0 <= resolved < total:
            raise _ToolError(f"index {index} is out of range; the browse view has {total} items")
        return resolved

    first, last = sorted((resolve(start), resolve(end)))
    wanted = paths[first:last + 1]
    if _boolean(args, "add"):
        wanted = list(dict.fromkeys([*(host_call("files.marked").get("paths", [])), *wanted]))
    return {"range": [first, last], "selected": _set_browse_marks(wanted), "total": total}


@tool("open_folder", "Open a folder", "Browse a folder in the current tab.", {"path": _STR}, ["path"],
      idempotent=True)
def open_folder(args):
    host_call("navigate.to", {"path": _string(args, "path")})
    return {"current_path": _current_path()}


@tool("navigate", "Navigate history",
      "Go back or forward in the folder history, or up to the parent folder, n times (default 1).",
      {"direction": _enum(["back", "forward", "up"]), "n": {"type": "integer", "minimum": 1, "default": 1}},
      ["direction"])
def navigate(args):
    direction = _choice(args, "direction", ("back", "forward", "up"))
    moved = host_call(f"navigate.{direction}", {"n": _integer(args, "n", 1, 1, 100)}).get("moved")
    return {"moved": moved, "current_path": _current_path()}


@tool("step_folder", "Step through folders",
      "Go to the next or previous folder in tree order. With media_only, skip folders without pictures or "
      "videos. path is null when there is no further folder.",
      {"direction": _enum(["next", "previous"]), "media_only": {"type": "boolean", "default": False}},
      ["direction"])
def step_folder(args):
    direction = _choice(args, "direction", ("next", "previous"))
    method = f"navigate.{direction}_media" if _boolean(args, "media_only") else f"navigate.{direction}"
    return host_call(method)


@tool("select_file", "Select a file",
      "Select an item in the current tab by name or path (file) or by position (index; negative counts from "
      "the end). Give exactly one. This selects; it does not open the item.",
      {"file": _STR, "index": _INT}, idempotent=True)
def select_file(args):
    file, index = _string(args, "file", required=False), _integer(args, "index")
    if (file is None) == (index is None):
        raise _ToolError("give exactly one of file and index")
    return host_call("files.select", {"file": file}) if file else host_call("files.select_index", {"index": index})


@tool("open_item", "Open the selected item",
      "Show the selected picture or video in the viewer. Does nothing if the viewer is already open.",
      idempotent=True)
def open_item(args):
    if _try("view.info") is not None:
        return {"viewer_open": True, "changed": False}
    run_action("win.toggle-viewer")
    return {"viewer_open": True, "changed": True}


@tool("close_viewer", "Close the viewer", "Close the viewer and return to the browse view.", idempotent=True)
def close_viewer(args):
    if _try("view.info") is None:
        return {"viewer_open": False, "changed": False}
    run_action("view.close")
    return {"viewer_open": False, "changed": True}


SIDEBAR_PANELS = ("sidebar", "thumbnails", "playlist", "folder_tree")
_PANEL_SETTINGS = {"thumbnails": "viewer.thumbnail-bar.shown",
                   "folder_tree": "window.sidebar.filesystem-expanded"}


def _panel_shown(panel):
    if panel in ("sidebar", "playlist"):
        window = _try("window.info") or {}
        return bool(window.get("show_sidebar" if panel == "sidebar" else "playlist_shown"))
    return bool((_try("settings.get", {"key": _PANEL_SETTINGS[panel]}) or {}).get("value"))


def _set_panel_shown(panel, shown):
    if panel == "sidebar":
        host_call("window.set_show_sidebar", {"show": shown})
    elif panel == "playlist":
        host_call("window.set_playlist_shown", {"show": shown})
    else:
        host_call("settings.set", {"key": _PANEL_SETTINGS[panel], "value": shown})


@tool("toggle_sidebar", "Toggle sidebar panels",
      "Show, hide or toggle the sidebar and its companion panels. Give panel (sidebar, thumbnails, playlist "
      "or folder_tree) with shown to set it, or just panel to toggle it. Or give sidebar, thumbnails, "
      "playlist and/or folder_tree booleans to set several at once. With none of these, the main sidebar is "
      "toggled. thumbnails is the viewer's thumbnail bar (a setting, so it applies next time the viewer "
      "opens too); folder_tree is the folder tree section of the sidebar; playlist is the playlist panel "
      "beside the page. Returns every panel's state afterwards.",
      {"panel": _enum(SIDEBAR_PANELS),
       "shown": {"type": "boolean", "description": "The state to set panel to. Left out, panel is toggled."},
       "sidebar": {"type": "boolean", "description": "Show the main sidebar."},
       "thumbnails": {"type": "boolean", "description": "Show the viewer's thumbnail bar."},
       "playlist": {"type": "boolean", "description": "Show the playlist panel."},
       "folder_tree": {"type": "boolean", "description": "Expand the folder tree section of the sidebar."}},
      idempotent=True)
def toggle_sidebar(args):
    requested = {}
    for panel in SIDEBAR_PANELS:
        if args.get(panel) is not None:
            requested[panel] = _boolean(args, panel)
    panel = _choice(args, "panel", SIDEBAR_PANELS, required=False)
    shown = _boolean(args, "shown") if args.get("shown") is not None else None
    if panel is not None:
        requested[panel] = shown if shown is not None else not _panel_shown(panel)
    elif shown is not None and not requested:
        requested["sidebar"] = shown
    if not requested:
        requested["sidebar"] = not _panel_shown("sidebar")
    for name, wanted in requested.items():
        if _panel_shown(name) != wanted:
            _set_panel_shown(name, wanted)
    return {name: _panel_shown(name) for name in SIDEBAR_PANELS}


# Tabs and bookmarks -----------------------------------------------------------------

@tool("list_tabs", "List tabs", "List the open tabs.", read_only=True)
def list_tabs(args):
    return host_call("tabs.list")


@tool("open_tab", "Open a tab", "Open a folder in a new tab.", {"path": _STR, "activate": {"type": "boolean"}},
      ["path"])
def open_tab(args):
    return host_call("tabs.open", {"path": _string(args, "path"), "activate": _boolean(args, "activate")})


@tool("activate_tab", "Switch tab", "Switch to a tab by index (from 0) or id. Give one.",
      {"index": _INT, "id": _INT}, idempotent=True)
def activate_tab(args):
    index, ident = _integer(args, "index"), _integer(args, "id")
    if (index is None) == (ident is None):
        raise _ToolError("give exactly one of index and id")
    return host_call("tabs.activate", {"index": index} if index is not None else {"id": ident})


@tool("close_tab", "Close a tab", "Close a tab by index.", {"index": _INT}, ["index"], destructive=True)
def close_tab(args):
    if "index" not in args:
        raise _ToolError("index is required")
    return host_call("tabs.close", {"index": _integer(args, "index")})


@tool("list_bookmarks", "List bookmarks", "List bookmarked folders.", read_only=True)
def list_bookmarks(args):
    return host_call("bookmarks.list")


@tool("add_bookmark", "Add a bookmark", "Bookmark a folder. The name defaults to the folder's own.",
      {"path": _STR, "name": _STR}, ["path"], idempotent=True)
def add_bookmark(args):
    return host_call("bookmarks.add", _pick({"path": _string(args, "path"), "name": _string(args, "name", False)},
                                            ("path", "name")))


@tool("remove_bookmark", "Remove a bookmark", "Remove a folder's bookmark.", {"path": _STR}, ["path"],
      destructive=True, idempotent=True)
def remove_bookmark(args):
    return host_call("bookmarks.remove", {"path": _string(args, "path")})


# Viewer and playback --------------------------------------------------------------------

VIEWER_NAVIGATE = ("previous", "next", "first", "last")
# Each command is an action, with the target and the value it passes, if any.
IMAGE_COMMANDS = {
    "zoom_in": ("zoom.in", "center"), "zoom_out": ("zoom.out", "center"), "zoom_reset": ("zoom.reset", None),
    "fit_window": ("image.fit", "window"),
    "fit_width": ("image.fit", "width"), "fit_height": ("image.fit", "height"), "fill": ("image.fit", "fill"),
    "original": ("image.fit", "original"), "cycle_fit": ("image.fit-cycle", None), "pan_up": ("view.pan", "up"),
    "pan_down": ("view.pan", "down"), "pan_left": ("view.pan", "left"), "pan_right": ("view.pan", "right"),
    "toggle_upscaled": ("image.toggle-upscaled", None), "compare_upscaled": ("image.compare-upscaled", None),
}
TRANSFORM_COMMANDS = {
    "rotate_cw": ("view.rotate", None, 90), "rotate_ccw": ("view.rotate", None, -90),
    "flip_h": ("view.flip", "horizontal", None), "flip_v": ("view.flip", "vertical", None),
    "set_rotation": ("view.set-rotation", None, None),
}
VIDEO_PLAYBACK_COMMANDS = {
    "play": "video.play-pause", "pause": "video.play-pause", "play_pause": "video.play-pause",
    "seek": "video.seek", "frame_step": "video.frame-seek", "chapter": "video.chapter",
    "set_speed": "video.set-speed", "adjust_speed": "video.adjust-speed", "repeat": "video.repeat",
    "mute": "video.mute", "volume": "video.volume",
}
VIDEO_VIEW_COMMANDS = {
    "zoom_in": ("zoom.in", "center"), "zoom_out": ("zoom.out", "center"), "zoom_reset": ("zoom.reset", None),
    "pan_up": ("view.pan", "up"), "pan_down": ("view.pan", "down"), "pan_left": ("view.pan", "left"),
    "pan_right": ("view.pan", "right"), "toggle_crop": ("video.toggle-crop", None),
    "cycle_crop": ("video.cycle-crop-ratio", None), "lock_crop": ("video.lock-crop", None),
    "toggle_backdrop": ("video.toggle-backdrop", None), "toggle_svp": ("video.toggle-svp", None),
    "set_aspect": ("video.set-aspect", None), "cycle_aspect": ("video.cycle-aspect", None),
    "timeline_set": ("video.timeline-set", None), "timeline_remove": ("video.timeline-remove", None),
    "timeline_clear": ("video.timeline-clear", None), "timeline_step": ("video.timeline-step", None),
    "set_thumbnail_frame": ("video.set-thumbnail-frame", None),
}
ASPECTS = ("auto", "4:3", "16:9", "9:16", "1:1", "3:2", "2:3", "21:9")


@tool("viewer_navigate", "Move through the viewer",
      "Show the previous, next, first or last item of the folder (or of the playlist while the viewer shows "
      "it). Use get_status afterwards to see what is shown.", {"to": _enum(VIEWER_NAVIGATE)}, ["to"])
def viewer_navigate(args):
    return run_action("view.step", target=_choice(args, "to", VIEWER_NAVIGATE))


@tool("image_view", "Zoom and fit a picture",
      "Zoom, fit mode and panning of a picture. Zoom and pan commands repeat `steps` times; zoom_reset puts "
      "the picture back as it was before it was zoomed. The fit commands set a mode; cycle_fit, toggle_upscaled "
      "and compare_upscaled switch state.",
      {"command": _enum(IMAGE_COMMANDS), "steps": {"type": "integer", "minimum": 1, "maximum": MAX_STEPS,
                                                    "default": 1}}, ["command"])
def image_view(args):
    action, target = IMAGE_COMMANDS[_choice(args, "command", IMAGE_COMMANDS)]
    steps = _integer(args, "steps", 1, 1, MAX_STEPS)
    # Zoom and pan act in the image's context, not wherever the desktop focus happens to be.
    context = "image" if action in ("zoom.in", "zoom.out", "zoom.reset", "view.pan") else None
    for _ in range(steps):
        result = run_action(action, target=target, context=context)
    return {**result, "steps": steps}


@tool("transform_view", "Rotate or flip",
      "Turn or mirror the picture or video. set_rotation needs degrees (0, 90, 180 or 270, clockwise from how "
      "the file has it).",
      {"command": _enum(TRANSFORM_COMMANDS), "degrees": {"type": "integer", "enum": [0, 90, 180, 270]}},
      ["command"])
def transform_view(args):
    command = _choice(args, "command", TRANSFORM_COMMANDS)
    action, target, value = TRANSFORM_COMMANDS[command]
    if command != "set_rotation":
        return run_action(action, value, target)
    degrees = _integer(args, "degrees")
    if degrees not in (0, 90, 180, 270):
        raise _ToolError("degrees must be 0, 90, 180 or 270")
    return run_action(action, degrees)


@tool("video_playback", "Control video playback",
      "Play, pause or toggle play, seek, step frames or chapters, set or adjust the speed, repeat, mute or change "
      "the volume. play and pause read the viewer's playing state and do nothing when it already matches; "
      "play_pause toggles either way. value is seconds for seek (negative goes back), frames for frame_step, a "
      "multiple of normal speed for set_speed (0.05 to 16, 1 is normal), a percentage change for adjust_speed "
      "(25 is 25% faster) and for volume (negative lowers). direction, next or previous, is for chapter. target "
      "says whether volume changes the current video or the application.",
      {"command": _enum(VIDEO_PLAYBACK_COMMANDS), "value": {"type": "number"},
       "target": _enum(["video", "application"]),
       "direction": _enum(["next", "previous"],
                           "For chapter: the chapter to go to.")}, ["command"])
def video_playback(args):
    command = _choice(args, "command", VIDEO_PLAYBACK_COMMANDS)
    value = _number(args, "value", required=command in ("seek", "frame_step", "set_speed", "adjust_speed", "volume"))
    target = _choice(args, "target", ("video", "application"), required=False)
    if target and command != "volume":
        raise _ToolError("target applies to volume only")
    direction = _choice(args, "direction", ("next", "previous"), required=False)
    if direction and command != "chapter":
        raise _ToolError("direction applies to chapter only")
    if command == "chapter":
        if direction is None:
            raise _ToolError("direction is required for chapter")
        return run_action(VIDEO_PLAYBACK_COMMANDS[command], target=direction)
    if command in ("play", "pause"):
        playing = (_try("view.info") or {}).get("playing")
        if playing is None:
            raise _ToolError("the viewer is not showing a video")
        if playing == (command == "play"):
            return {"playing": playing, "changed": False}
        return {**run_action(VIDEO_PLAYBACK_COMMANDS[command]), "changed": True}
    return run_action(VIDEO_PLAYBACK_COMMANDS[command], value, target)


@tool("video_view", "Frame a video",
      "Zoom and pan a video, change its aspect ratio (set_aspect needs aspect; auto is the video's own), toggle "
      "crop detection (cycle_crop steps its shape, lock_crop holds the crop it has), the blurred backdrop or SVP "
      "interpolation, manage the settings that apply from a position on (timeline_set applies the video's turn, "
      "mirror, zoom, crop and speed from here; timeline_step goes to the next or previous such position), or make "
      "the frame shown now the video's thumbnail (set_thumbnail_frame).",
      {"command": _enum(VIDEO_VIEW_COMMANDS), "aspect": _enum(ASPECTS),
       "direction": _enum(["next", "previous", "forward", "backward", "reset"],
                           "For cycle_crop: forward, backward or reset. For timeline_step: next or previous.")},
      ["command"])
def video_view(args):
    command = _choice(args, "command", VIDEO_VIEW_COMMANDS)
    action, target = VIDEO_VIEW_COMMANDS[command]
    direction = args.get("direction")
    if command == "set_aspect":
        target = _choice(args, "aspect", ASPECTS)
    elif command == "cycle_crop":
        target = _choice(args, "direction", ("forward", "backward", "reset"), required=False) or "forward"
    elif command == "timeline_step":
        target = _choice(args, "direction", ("next", "previous"))
    elif direction is not None:
        raise _ToolError("direction applies to cycle_crop and timeline_step only")
    # Zoom and pan act in the video's context, not wherever the desktop focus happens to be.
    context = "video" if action in ("zoom.in", "zoom.out", "zoom.reset", "view.pan") else None
    return run_action(action, target=target, context=context)


@tool("slideshow", "Slideshow",
      "Start, stop or toggle the slideshow, or switch its shuffle order (toggle_shuffle). start and stop read the "
      "viewer's slideshow state (as view_info reports it) and do nothing when it already matches; toggle runs "
      "either way. The shuffle order has no readback, so it can only be toggled.",
      {"command": _enum(["start", "stop", "toggle", "toggle_shuffle"])}, ["command"])
def slideshow(args):
    command = _choice(args, "command", ("start", "stop", "toggle", "toggle_shuffle"))
    if command == "toggle_shuffle":
        return run_action("view.toggle-slideshow-shuffle")
    if command == "toggle":
        return run_action("view.toggle-slideshow")
    viewer = _try("view.info")
    if viewer is None:
        raise _ToolError("the viewer is not open")
    running = bool(viewer.get("slideshow"))
    if running == (command == "start"):
        return {"slideshow": running, "changed": False}
    return {**run_action("view.toggle-slideshow"), "slideshow": command == "start", "changed": True}


PLAYLIST_COMMANDS = ("play", "next", "previous", "first", "last", "shuffle")


@tool("playlist_control", "Control the playlist",
      "Show the playlist in the viewer (play), move through it, or switch its shuffle order (shuffle).",
      {"command": _enum(PLAYLIST_COMMANDS)}, ["command"])
def playlist_control(args):
    command = _choice(args, "command", PLAYLIST_COMMANDS)
    if command in ("play", "shuffle"):
        return run_action(f"playlist.{command}")
    return run_action("playlist.step", target=command)


@tool("get_playlist", "Get the playlist",
      "The playlist in the order it plays in, with the position of the item it is on (current, from 0).",
      {"limit": {"type": "integer", "minimum": 1, "maximum": 500, "default": 100}, "offset": _OFFSET},
      read_only=True)
def get_playlist(args):
    limit = _integer(args, "limit", 100, 1, 500)
    offset = _integer(args, "offset", 0, 0)
    playlist = host_call("playlist.get")
    return {**playlist, "offset": offset, "items": playlist.get("items", [])[offset:offset + limit]}


@tool("playlist_toggle_item", "Add or remove from the playlist",
      "Add the item the viewer shows (or, while browsing, the marked items or the one under the cursor) to the "
      "playlist, or remove it if it is there.")
def playlist_toggle_item(args):
    return run_action("playlist.toggle")


@tool("add_to_playlist", "Add to the playlist",
      "Add one or more files to the end of the playlist. A folder adds every picture and video in and under "
      "it. Files already in the playlist are skipped. Returns how many were added and the new total.",
      {"paths": {"type": "array", "items": _STR, "minItems": 1, "maxItems": MAX_PLAYLIST_PATHS}},
      ["paths"])
def add_to_playlist(args):
    return host_call("playlist.add", {"paths": _paths(args, MAX_PLAYLIST_PATHS)})


@tool("remove_from_playlist", "Remove from the playlist",
      "Remove one or more files from the playlist. A folder removes everything in and under it. Returns how "
      "many were removed and the new total.",
      {"paths": {"type": "array", "items": _STR, "minItems": 1, "maxItems": MAX_PLAYLIST_PATHS}},
      ["paths"], idempotent=True)
def remove_from_playlist(args):
    return host_call("playlist.remove", {"paths": _paths(args, MAX_PLAYLIST_PATHS)})


@tool("remove_from_playlist_by_position", "Remove a playlist item by position",
      "Remove the item at a position in the order get_playlist shows, 0-based; a negative position counts "
      "back from the end. Returns the position removed at, its path, and the new total.",
      {"position": _INT}, ["position"])
def remove_from_playlist_by_position(args):
    position = _integer(args, "position")
    if position is None:
        raise _ToolError("position is required")
    playlist = host_call("playlist.get")
    total = playlist.get("total", len(playlist.get("items", [])))
    index = position + total if position < 0 else position
    if not 0 <= index < total:
        raise _ToolError(f"position {position} is out of range; the playlist has {total} items")
    result = host_call("playlist.remove_at", {"index": index})
    return {"position": index, "removed": result.get("removed", False),
            "path": result.get("path"), "total": result.get("total", total - 1)}


@tool("clear_playlist", "Clear the playlist",
      "Take every item off the playlist. The files stay where they are.",
      destructive=True, idempotent=True)
def clear_playlist(args):
    return host_call("playlist.clear")


@tool("save_playlist", "Save the playlist to a file",
      "Save the playlist to a file, in the format its extension names (m3u, m3u8, pls or xspf; a name with "
      "no extension becomes an .xspf file). Returns the file written and the playlist's total.",
      {"path": _STR}, ["path"], idempotent=True)
def save_playlist(args):
    return host_call("playlist.save", {"path": _string(args, "path")})


@tool("load_playlist", "Load a playlist file",
      "Load a playlist file (m3u, m3u8, pls or xspf). With mode add (the default) its items are added to "
      "the end of the playlist; with replace the current playlist is discarded first (the files are not "
      "touched). Returns how many items it held, how many entries were left out for not being a picture or "
      "video rsimgv can open, and the new total.",
      {"path": _STR, "mode": _enum(["add", "replace"],
                                    "add appends to the playlist; replace discards the current one first.")},
      ["path"])
def load_playlist(args):
    mode = _choice(args, "mode", ("add", "replace"), required=False) or "add"
    return host_call("playlist.load", {"path": _string(args, "path"), "replace": mode == "replace"})


@tool("rate_item", "Rate an item",
      "Give an item a rating of 1 to 5 stars, or take its rating away with 0 or by leaving stars unset. With "
      "path, that file is rated, by its viewing-history entry, wherever it is; without one, the item the "
      "viewer shows is rated, and the call fails when the viewer is not open. The rating is kept with the "
      "item's viewing history (get_history reports it scaled to 1 to 100) and shared with plugins such as Stash.",
      {"path": _STR,
       "stars": {"type": ["integer", "null"], "minimum": 0, "maximum": 5,
                 "description": "1 to 5 stars. 0, null or leaving it out takes the rating away."}})
def rate_item(args):
    raw_stars = args.get("stars")
    if raw_stars is None or (isinstance(raw_stars, str) and raw_stars.lower() in ("", "none", "clear", "unset")):
        stars = 0
    else:
        stars = _integer(args, "stars", None, 0, 5)
    path = _string(args, "path", required=False)
    rating = None if stars == 0 else stars * 20
    if path:
        history = host_call("history.set", {"path": path, "rating": rating})
        return {"path": path, "stars": stars, "rating": history.get("rating"), "history": history}
    viewer = _try("view.info")
    if viewer is None:
        raise _ToolError("no path given and the viewer is not open")
    result = run_action("item.rate", target="clear" if stars == 0 else str(stars))
    return {**result, "filename": viewer.get("filename"), "stars": stars, "rating": rating}


# Settings and messages ----------------------------------------------------------------------

@tool("describe_settings", "Describe settings",
      "List application settings with type, description, default and current value, optionally filtered by text "
      "in the key or description.",
      {"query": _STR, "limit": {"type": "integer", "minimum": 1, "maximum": 200, "default": 50}}, read_only=True)
def describe_settings(args):
    query = (_string(args, "query", required=False) or "").lower()
    limit = _integer(args, "limit", 50, 1, 200)
    settings = [setting for setting in host_call("settings.describe").get("settings", [])
                if not _setting_excluded(setting.get("key", ""))
                and (not query or query in setting.get("key", "").lower()
                     or query in (setting.get("description") or "").lower())]
    return {"total": len(settings), "settings": settings[:limit]}


@tool("get_setting", "Read a setting", "Read one application setting.", {"key": _STR}, ["key"], read_only=True)
def get_setting(args):
    key = _string(args, "key")
    if _setting_excluded(key):
        raise _ToolError(f"{key} is not available over MCP")
    return host_call("settings.get", {"key": key})


@tool("set_setting", "Change a setting",
      "Change an application setting; a null value resets it to its default. Settings that decide which plugins "
      "load are not available.", {"key": _STR, "value": {}}, ["key"], idempotent=True)
def set_setting(args):
    key = _string(args, "key")
    if _setting_excluded(key):
        raise _ToolError(f"{key} is not available over MCP")
    return host_call("settings.set", {"key": key, "value": args.get("value")})


@tool("show_message", "Show a message",
      "Show a message over the rsimgv window, for the person at the desktop. A persistent message stays until it "
      "is dismissed (dismiss_message); otherwise it goes away after seconds. dismissible chooses whether it has "
      "a close button. The result gives the message's id, for update_message and dismiss_message.",
      {"text": _STR, "level": _enum(["info", "success", "warning", "error", "plain"]),
       "seconds": {"type": "number", "exclusiveMinimum": 0, "default": 4},
       "position": _enum(["top-left", "top-center", "top-right", "bottom-left", "bottom-center", "bottom-right"]),
       "persistent": {"type": "boolean", "default": False,
                      "description": "Keep the message up until it is dismissed. Ignored seconds then."},
       "dismissible": {"type": "boolean",
                       "description": "Whether the message has a close button. Left out, rsimgv's choice applies."}},
      ["text"])
def show_message(args):
    params = {"text": _string(args, "text")}
    params.update(_pick(args, ("level", "position")))
    for flag in ("persistent", "dismissible"):
        if args.get(flag) is not None:
            params[flag] = _boolean(args, flag)
    seconds = _number(args, "seconds")
    if seconds is not None:
        if seconds <= 0:
            raise _ToolError("seconds must be above 0")
        params["seconds"] = seconds
    return host_call("messages.show", params)


@tool("update_message", "Update a message", "Change the text of a message that is still shown.",
      {"id": _INT, "text": _STR}, ["id", "text"], idempotent=True)
def update_message(args):
    ident = _integer(args, "id")
    if ident is None:
        raise _ToolError("id is required")
    return host_call("messages.update", {"id": ident, "text": _string(args, "text")})


@tool("dismiss_message", "Dismiss a message",
      "Take down one message shown over the window, or every message when id is left out.",
      {"id": _INT}, destructive=True, idempotent=True)
def dismiss_message(args):
    ident = _integer(args, "id")
    return host_call("messages.dismiss", {"id": ident} if ident is not None else {})


# Discovery and the escape hatches ----------------------------------------------------------

SCOPES = ("global", "browse", "view", "image", "video", "playlist", "tree")


@tool("list_actions", "Find actions",
      "Find actions for run_action by text in the name, label or description, optionally limited to a scope. "
      "Includes plugin actions. value and target are null unless the action takes one: value gives its unit "
      "and range, target its choices. contexts lists the contexts the action can act in (global, browse, view, "
      "image, video, playlist, tree), for run_action's context. Most things have a dedicated tool; use this "
      "for the rest.",
      {"query": _STR, "scope": _enum(SCOPES), "limit": {"type": "integer", "minimum": 1, "maximum": 200,
                                                          "default": 50}}, read_only=True)
def list_actions(args):
    query = (_string(args, "query", required=False) or "").lower()
    scope = _choice(args, "scope", SCOPES, required=False)
    limit = _integer(args, "limit", 50, 1, 200)
    actions = []
    for action in host_call("actions.list").get("actions", []):
        name = action.get("name", "")
        if _action_excluded(name):
            continue
        if scope and scope != action.get("scope") and scope not in (action.get("contexts") or []):
            continue
        if query and not any(query in (action.get(key) or "").lower() for key in ("name", "label", "description")):
            continue
        actions.append({key: action.get(key)
                        for key in ("name", "label", "description", "scope", "contexts", "value", "target")})
    return {"total": len(actions), "actions": actions[:limit]}


@tool("run_action", "Run an action",
      "Run an action by name (find it with list_actions). value is a number and target a string, for the few "
      "actions that take them. context names the context the action acts in, for actions whose effect depends "
      "on it (zoom.in enlarges the browse view's items in browse, the picture in image and the video in video). "
      "Plugin actions can take up to two minutes.",
      {"name": _STR, "value": {"type": "number"}, "target": _STR, "context": _enum(SCOPES)}, ["name"])
def run_action_tool(args):
    name = _string(args, "name")
    value, target = _number(args, "value"), _string(args, "target", required=False)
    context = _choice(args, "context", SCOPES, required=False)
    if value is not None or target is not None or context is not None:
        _check_argument(name, value, target, context)
    return run_action(name, value, target, context)


def _check_argument(name, value, target, context=None):
    """Rejects a value, target or context the action does not take, or that is outside what it takes."""
    action = next((action for action in host_call("actions.list").get("actions", [])
                   if action.get("name") == name), None)
    if action is None:
        return  # the host reports an unknown action
    info = action.get("value")
    if value is not None:
        if not info:
            raise _ToolError(f"{name} does not take a value")
        if not info["min"] <= value <= info["max"]:
            raise _ToolError(f"value for {name} must be between {info['min']} and {info['max']} ({info['unit']})")
    choices = action.get("target")
    if target is not None:
        if not choices:
            raise _ToolError(f"{name} does not take a target")
        names = [choice["name"] for choice in choices["choices"]]
        if target not in names:
            raise _ToolError(f"target for {name} must be one of: {', '.join(names)}")
    if context is not None and context not in (action.get("contexts") or []):
        contexts = ", ".join(action.get("contexts") or [])
        raise _ToolError(f"{name} cannot act in the context {context}; it acts in: {contexts}")


@tool("list_plugins", "List plugins", "List the plugins rsimgv has loaded.", read_only=True)
def list_plugins(args):
    result = host_call("plugins.list")
    return result if isinstance(result, dict) else {"plugins": result}


@tool("call_method", "Call a host method",
      "Call any host method by name, as on the IPC socket (see src/services/remote.rs). It bypasses the limits "
      "the other tools apply. Off unless the plugin's allow_raw_methods setting is on.",
      {"method": _STR, "params": {"type": "object"}}, ["method"], destructive=True, raw=True)
def call_method(args):
    params = args.get("params") or {}
    if not isinstance(params, dict):
        raise _ToolError("params must be an object")
    return host_call(_string(args, "method"), params)


class Plugin:
    def __init__(self):
        self._server = None
        self._thread = None
        self._token = ""
        self._read_only = False
        self._allow_raw = False

    def activate(self, host):
        config = self._load_config()
        self._token = str(config["token"])
        self._read_only = bool(config["read_only"])
        self._allow_raw = bool(config["allow_raw_methods"])
        bind = str(config["bind_address"]).strip() or DEFAULTS["bind_address"]
        if not self._is_loopback(bind) and not self._token:
            rsimgv.notify("MCP Server: set an access token before listening on "
                          f"{bind}; the server is not running.", level="error", seconds=10)
            return
        plugin = self
        port = int(config["port"])

        class Handler(BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, fmt, *args):
                pass

            def do_POST(self):
                plugin._post(self)

            def do_GET(self):
                self._send(405, b"", {"Allow": "POST"})

            def do_DELETE(self):
                self._send(405, b"", {"Allow": "POST"})

            def _send(self, status, body=b"", headers=None):
                self.send_response(status)
                for key, value in (headers or {}).items():
                    self.send_header(key, value)
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                if body:
                    self.wfile.write(body)

        try:
            self._server = ThreadingHTTPServer((bind, port), Handler)
        except OSError as exc:
            rsimgv.notify(f"MCP Server: cannot listen on {bind}:{port}: {exc}", level="error", seconds=10)
            return
        self._server.daemon_threads = True
        self._thread = threading.Thread(target=self._server.serve_forever, name="rsimgv-mcp", daemon=True)
        self._thread.start()
        rsimgv.host.log("info", f"MCP server listening on http://{bind}:{port}/mcp")

    def deactivate(self):
        server, self._server = self._server, None
        if server is not None:
            threading.Thread(target=server.shutdown, daemon=True).start()
            server.server_close()

    # HTTP -----------------------------------------------------------------

    def _post(self, handler):
        if not self._allowed(handler):
            handler._send(403, b"forbidden")
            return
        if urlsplit(handler.path).path != "/mcp":
            handler._send(404, b"not found")
            return
        try:
            length = int(handler.headers.get("Content-Length", "0"))
        except ValueError:
            length = -1
        if not 0 < length <= MAX_BODY:
            handler._send(400, b"bad request")
            return
        try:
            message = json.loads(handler.rfile.read(length))
        except ValueError:
            self._reply(handler, {"jsonrpc": "2.0", "id": None,
                                  "error": {"code": -32700, "message": "parse error"}})
            return
        if isinstance(message, list):
            responses = [r for r in (self._dispatch(m) for m in message) if r is not None]
            if responses:
                self._reply(handler, responses)
            else:
                handler._send(202)
            return
        response = self._dispatch(message)
        if response is None:
            handler._send(202)
        else:
            self._reply(handler, response)

    def _reply(self, handler, payload):
        body = json.dumps(payload).encode("utf-8")
        handler._send(200, body, {"Content-Type": "application/json"})

    def _allowed(self, handler):
        if self._token:
            # The token authenticates the client, so Host and Origin need no check.
            supplied = handler.headers.get("Authorization") or ""
            return hmac.compare_digest(supplied.encode(), f"Bearer {self._token}".encode())
        # Without a token the server is loopback-only; reject DNS rebinding.
        host = urlsplit("//" + (handler.headers.get("Host") or "")).hostname
        if host not in LOCAL_HOSTS:
            return False
        origin = handler.headers.get("Origin")
        if origin and (urlsplit(origin).hostname or "") not in ("127.0.0.1", "localhost", "::1"):
            return False
        return True

    @staticmethod
    def _is_loopback(address):
        if address == "localhost":
            return True
        try:
            return ipaddress.ip_address(address).is_loopback
        except ValueError:
            return False

    # JSON-RPC -------------------------------------------------------------

    def _enabled(self, tool):
        if self._read_only and not tool.read_only:
            return False
        return self._allow_raw or not tool.raw

    def _dispatch(self, message):
        if not isinstance(message, dict):
            return {"jsonrpc": "2.0", "id": None, "error": {"code": -32600, "message": "invalid request"}}
        method = message.get("method")
        ident = message.get("id")
        params = message.get("params") or {}
        if ident is None:  # a notification or stray response
            return None
        try:
            if method == "initialize":
                requested = params.get("protocolVersion")
                version = requested if requested in PROTOCOL_VERSIONS else PROTOCOL_VERSIONS[0]
                result = {
                    "protocolVersion": version,
                    "capabilities": {"tools": {"listChanged": False}},
                    "serverInfo": {"name": "rsimgv", "version": rsimgv.__version__},
                    "instructions": "Controls the rsimgv media viewer and file explorer. Start with get_status. "
                                    "Use list_actions and run_action for anything without its own tool.",
                }
            elif method == "ping":
                result = {}
            elif method == "tools/list":
                result = {"tools": [tool.listing() for tool in TOOLS.values() if self._enabled(tool)]}
            elif method == "tools/call":
                result = self._call_tool(params.get("name"), params.get("arguments") or {})
            else:
                return {"jsonrpc": "2.0", "id": ident,
                        "error": {"code": -32601, "message": f"unknown method {method}"}}
        except Exception as exc:  # a failure outside the tool itself
            return {"jsonrpc": "2.0", "id": ident, "error": {"code": -32603, "message": str(exc)}}
        return {"jsonrpc": "2.0", "id": ident, "result": result}

    def _call_tool(self, name, arguments):
        tool = TOOLS.get(name)
        if tool is None or not self._enabled(tool):
            raise ValueError(f"unknown tool {name}")
        if not isinstance(arguments, dict):
            raise ValueError("arguments must be an object")
        try:
            return _render(tool.handler(arguments))
        except _ToolError as exc:
            return {"content": [{"type": "text", "text": str(exc)}], "isError": True}

    def _load_config(self):
        config = dict(DEFAULTS)
        path = os.path.join(os.path.dirname(rsimgv.host.config_path()), "config.json")
        try:
            with open(path, "r", encoding="utf-8") as file:
                loaded = json.load(file)
            if isinstance(loaded, dict):
                config.update({k: v for k, v in loaded.items() if k in DEFAULTS})
        except FileNotFoundError:
            pass
        except Exception as exc:
            rsimgv.notify(f"MCP Server: cannot read {path}: {exc}", level="warning", seconds=8)
        try:
            config["port"] = int(config["port"])
        except (TypeError, ValueError):
            config["port"] = DEFAULTS["port"]
        return config
