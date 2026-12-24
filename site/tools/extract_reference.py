#!/usr/bin/env python3
"""Generate the keybinding and settings reference fragments from the rsimgv source.

Usage: extract_reference.py [PATH_TO_RSIMGV]   (default: the repository containing site/)

Reads src/keybindings/actions.rs and data/au.topher.rsimgv.gschema.xml and writes
content/_keybindings.html and content/_settings.html, which the documentation pages include.
"""

import html
import re
import sys
import xml.etree.ElementTree as ET
from pathlib import Path

root = Path(sys.argv[1] if len(sys.argv) > 1 else Path(__file__).resolve().parent.parent.parent)
out = Path(__file__).resolve().parent.parent / "content"
esc = html.escape


def rust_str(text):
    return text.replace('\\"', '"').replace("\\'", "'")


# A context and how the editor names it, in the order Scope::ALL lists them, and its name in the source.
SCOPES = [
    ("global", "Global"),
    ("browse", "Browsing"),
    ("view", "Viewer"),
    ("image", "Picture"),
    ("video", "Video"),
    ("playlist", "Playlist"),
    ("tree", "Folder Tree"),
]
SCOPE_TITLES = dict(SCOPES)
SCOPE_IDS = {"Global": "global", "Browse": "browse", "View": "view", "Image": "image", "Video": "video",
             "Playlist": "playlist", "Tree": "tree"}

# The groups the editor lists actions under, following ActionInfo::group in the source, with what each covers.
GROUPS = [
    ("Window", "The application and the window: settings, panels, focus, notifications and scripts."),
    ("Navigation", "Moving between folders."),
    ("Lists", "The browse view, the playlist and the folder tree. Each acts on the list its binding is in."),
    ("Browsing", "The browse view's items and what it lists."),
    ("Search", "Searching the browse view or the playlist, whichever the binding is in."),
    ("Zoom", "Zooming the picture, the video, or the browse view's items, whichever the binding is in."),
    ("Viewer", "The viewer, for pictures and videos alike."),
    ("Picture", "Pictures in the viewer."),
    ("Video", "Videos in the viewer."),
    ("Playlist", "The playlist, from anywhere or while it has the focus."),
    ("Folder Tree", "The folder tree, while it has the focus."),
]
GROUP_OF_PREFIX = {"nav": "Navigation", "cursor": "Lists", "search": "Search", "browse": "Browsing", "zoom": "Zoom",
                   "view": "Viewer", "image": "Picture", "video": "Video", "playlist": "Playlist",
                   "tree": "Folder Tree"}


def group_of(name):
    return GROUP_OF_PREFIX.get(name.split(".")[0], "Window")


def pairs(text):
    """The (name, label) pairs of a Rust slice of choices, such as `&[("up", "Up"), ...]`."""
    found = []
    for first, label in re.findall(r'\(\s*("[^"]*"|VolumeTarget::\w+\.name\(\))\s*,\s*"([^"]*)"\s*\)', text):
        name = first.strip('"') if first.startswith('"') else first.split("::")[1].split(".")[0].lower()
        found.append((name, label))
    return found


def actions():
    """Every action in the catalogue: its name, label, description, the contexts it can be bound in, its home
    context, the choices it takes (label, default and (name, label) pairs) or None, the label of the value it takes or None,
    and its default keys, each a (chord, context, target, value)."""
    src = (root / "src/keybindings/actions.rs").read_text()
    context_sets = {"ANYWHERE": [scope for scope, _ in SCOPES]}
    for const, body in re.findall(r"const (\w+): &\[Scope\] = &\[([^\]]*)\];", src):
        context_sets[const] = [SCOPE_IDS[ident] for ident in re.findall(r"Scope::(\w+)", body)]
    choice_sets = {}
    for const, body in re.findall(r"pub const (\w+): &\[\(&str, &str\)\] =\s*&\[(.*?)\];", src, re.S):
        choice_sets[const] = pairs(body)
    table = src[src.index("pub const ACTIONS"):src.index("pub struct Renamed")]
    starts = [match.start() for match in re.finditer(r"^\s*action\(", table, re.M)]
    consts = {"NOTIFY_ACTION": "win.notify", "SCRIPT_ACTION": "script"}
    result = []
    for start, end in zip(starts, starts[1:] + [len(table)]):
        entry = table[start:end]
        head = re.match(
            r'\s*action\(\s*([^,]+?),\s*"((?:[^"\\]|\\.)*)",\s*"[^"]*",\s*"((?:[^"\\]|\\.)*)",?\s*\)', entry, re.S
        )
        name = consts.get(head.group(1), head.group(1).strip('"'))
        label, desc = rust_str(head.group(2)), rust_str(head.group(3))
        within = re.search(r"\.within\((\w+),\s*Scope::(\w+)\)", entry)
        contexts, home = (context_sets[within.group(1)], SCOPE_IDS[within.group(2)]) if within else (context_sets["ANYWHERE"], "global")
        choosing = re.search(r'targets\(\s*"([^"]*)",\s*("[^"]*"|VolumeTarget::\w+\.name\(\)),\s*(\w+|&\[.*?\])\s*,?\s*\)\)', entry, re.S)
        choices = None
        if choosing:
            default = pairs(f"({choosing.group(2)}, \"\")")[0][0]
            listed = choosing.group(3)
            choices = (choosing.group(1), default, choice_sets[listed] if listed in choice_sets else pairs(listed))
        taking = re.search(r'ValueInfo \{ label: "([^"]*)"', entry)
        keys = []
        listed_keys = re.search(r"keys!\[(.*?)\]\)", entry, re.S)
        if listed_keys:
            for chord, context, target, value in re.findall(
                r'"([^"]+)"(?:\s*@\s*(\w+))?(?:\s*=>\s*"([^"]+)")?(?:\s*\*\s*(-?[\d.]+))?', listed_keys.group(1)
            ):
                keys.append((chord, SCOPE_IDS[context] if context else home, target or None, value or None))
        result.append((name, label, desc, contexts, home, choices, taking.group(1) if taking else None, keys))
    return result


def pretty(chord):
    names = {
        "comma": ",", "period": ".", "equal": "=", "minus": "-", "return": "Enter", "escape": "Esc",
        "page_up": "Page Up", "page_down": "Page Down", "backspace": "Backspace", "space": "Space",
        "bracketleft": "[", "bracketright": "]", "up": "Up", "down": "Down", "left": "Left",
        "right": "Right", "home": "Home", "end": "End", "insert": "Insert", "delete": "Delete",
        "tab": "Tab",
    }
    parts = chord.split("+")
    shown = []
    for part in parts:
        if part in names:
            shown.append(names[part])
        elif re.fullmatch(r"f\d{1,2}", part):
            shown.append(part.upper())
        elif len(part) == 1:
            shown.append(part.upper())
        else:
            shown.append(part.replace("_", " ").capitalize())
    return "<kbd>" + "</kbd>+<kbd>".join(esc(p) for p in shown) + "</kbd>"


def key_cell(key, home, choices):
    """A default key, with what it chooses and where it is bound when that is not the action's own context."""
    chord, context, target, value = key
    notes = []
    if choices:
        label, default, listed = choices
        notes.append(dict(listed).get(target or default, target or default))
    if value is not None:
        number = float(value)
        notes.append(f"{number:+g}")
    if context != home:
        notes.append(f"in {SCOPE_TITLES[context]}")
    note = f' <span class="muted">({esc(", ".join(notes))})</span>' if notes else ""
    return pretty(chord) + note


def write_keybindings():
    grouped = {group: [] for group, _ in GROUPS}
    for action in actions():
        grouped[group_of(action[0])].append(action)
    parts = []
    for group, blurb in GROUPS:
        slug = group.lower().replace(" ", "-")
        parts.append(f'<h3 id="keys-{slug}">{group}</h3>\n<p>{blurb}</p>')
        parts.append('<div class="table-wrap"><table>\n<thead><tr><th>Action</th><th>Default keys</th><th>What it does</th><th>Can be bound in</th></tr></thead>\n<tbody>')
        for name, label, desc, contexts, home, choices, value, keys in grouped[group]:
            keycell = "<br>".join(key_cell(key, home, choices) for key in keys) or '<span class="muted">unbound</span>'
            details = esc(desc)
            if choices:
                details += f'<br><span class="muted">{esc(choices[0])}: {esc(", ".join(title for _, title in choices[2]))}</span>'
            if value:
                details += f'<br><span class="muted">Takes a value: {esc(value)}</span>'
            where = ", ".join(
                f"<strong>{SCOPE_TITLES[scope]}</strong>" if scope == home else SCOPE_TITLES[scope] for scope in contexts
            )
            parts.append(
                f'<tr><td><strong>{esc(label)}</strong><br><code>{esc(name)}</code></td><td class="keys">{keycell}</td>'
                f"<td>{details}</td><td>{where}</td></tr>"
            )
        parts.append("</tbody></table></div>")
    (out / "_keybindings.html").write_text("\n".join(parts) + "\n")
    return sum(len(v) for v in grouped.values())


# The settings, grouped as the documentation covers them. Every key the schema has must be named here, so a
# setting added to the application shows up as a warning rather than silently going undocumented.
SECTIONS = [
    ("Window and start-up", [
        "window.width", "window.height", "window.maximized",
        "window.sidebar.width", "window.sidebar.bookmarks-expanded", "window.sidebar.filesystem-expanded",
        "window.sidebar.animations", "window.sidebar.animation-ms", "window.chat-width",
        "start.location", "start.directory", "start.last-directory", "start.last-file",
    ]),
    ("Browsing", [
        "browse.show-hidden", "browse.media-only", "browse.show-images", "browse.show-videos", "browse.favourites-only",
        "browse.show-directories", "browse.collapse-on-navigate", "browse.item-size",
        "browse.filename-display", "browse.video-frame-previews", "browse.rating-badges", "browse.remote-titles",
        "browse.info.layout", "browse.info.fields",
        "browse.sort.by", "browse.sort.order", "browse.sort.remember-per-folder",
        "browse.folder-previews.enabled", "browse.folder-previews.count", "browse.folder-previews.fit",
        "browse.folder-previews.cycle", "browse.tree-monitoring",
    ]),
    ("Thumbnails", [
        "thumbnails.threads", "thumbnails.cache", "thumbnails.aggression", "thumbnails.unload-offscreen",
        "thumbnails.max-image-size", "thumbnails.max-video-size", "thumbnails.crop", "thumbnails.crop-video",
    ]),
    ("Viewer", [
        "viewer.open-fullscreen", "viewer.auto-hide-cursor", "viewer.image-info-in-title",
        "viewer.blurred-background", "viewer.overlay-layout", "viewer.folder-end",
        "viewer.slideshow-delay", "viewer.slideshow-shuffle",
        "viewer.status-bar.shown", "viewer.status-bar.overlay-position",
        "viewer.thumbnail-bar.side", "viewer.thumbnail-bar.shown", "viewer.thumbnail-bar.overlay",
        "viewer.thumbnail-bar.pinned", "viewer.thumbnail-bar.size", "viewer.thumbnail-bar.names",
        "screenshot.directory", "screenshot.filename",
    ]),
    ("Pictures", [
        "image.fit", "image.keep-fit", "image.original-focus", "image.unlock-minimum-zoom",
        "image.zoom-step", "image.expand-up-to-factor", "image.zoom-indicator", "image.smooth-scrolling",
        "image.scaling-filter", "image.smooth-upscaling", "image.preloading",
    ]),
    ("Video", [
        "video.backend", "video.start-delay", "video.scaled-times", "video.app-volume",
        "video.mpv.args", "video.mpv.opengl",
        "video.crop.enabled", "video.crop.method", "video.crop.ratio", "video.crop.trim",
        "video.backdrop.enabled", "video.backdrop.zoom", "video.backdrop.blur", "video.backdrop.dim",
        "video.controls.locked", "video.controls.x", "video.controls.y", "video.controls.width",
    ]),
    ("SVP", [
        "video.svp.enabled", "video.svp.nvof", "video.svp.plugin-directory",
        "video.svp.fps.mode", "video.svp.fps.target", "video.svp.fps.minimum", "video.svp.fps.maximum",
        "video.svp.seek-bypass.enabled", "video.svp.seek-bypass.delay",
    ]),
    ("Remembered file settings", [
        "remember.enabled", "remember.position", "remember.speed", "remember.volume", "remember.aspect",
        "remember.rotation", "remember.zoom", "remember.pan",
    ]),
    ("Viewing history", [
        "history.enabled", "history.images", "history.image-seconds", "history.videos",
        "history.video-seconds", "history.video-percent", "history.count-paused", "history.heatmap", "history.heatmap-min-percent", "history.heatmap-per-play", "history.show-stats",
        "history.dialog-sort-column", "history.dialog-sort-descending",
    ]),
    ("Playlist", [
        "playlist.fetch-in-background", "playlist.repeat", "playlist.shown", "playlist.width",
        "playlist.detached", "playlist.sort",
        "playlist.columns.position", "playlist.columns.name", "playlist.columns.length",
        "playlist.columns.filename", "playlist.columns.widths",
        "playlist.window.width", "playlist.window.height", "playlist.window.headerbar",
    ]),
    ("Mouse and scrolling", [
        "mouse.left-click", "mouse.left-double-click", "mouse.right-click", "mouse.right-double-click", "mouse.middle-click", "mouse.middle-double-click", "mouse.back-click", "mouse.back-double-click", "mouse.forward-click", "mouse.forward-double-click", "mouse.drag-window", "mouse.drag-window-modifier", "mouse.scroll.image", "mouse.scroll.zoom-modifier", "mouse.scroll.zoom-at-cursor", "mouse.scroll.video", "mouse.scroll.speed",
    ]),
    ("Remote control", [
        "remote.socket.enabled", "remote.socket.path", "remote.external-access",
        "remote.tcp.enabled", "remote.tcp.port", "remote.http.enabled", "remote.http.port",
        "remote.mcp.enabled", "remote.mcp.port", "remote.mcp.bind-address", "remote.mcp.token",
        "remote.mcp.read-only", "remote.mcp.allow-raw-methods",
    ]),
    ("Scripts", ["scripts.list"]),
    ("Plugins", ["plugins.enabled", "plugins.extra-directories", "plugins.allow-reloading", "plugins.auto-reload", "plugins.allow-individual-reload"]),
]


def schema_settings():
    """Every key in the schema by its dotted name, with the group it is written under in the settings file."""
    tree = ET.parse(root / "data/au.topher.rsimgv.gschema.xml").getroot()
    root_path = tree.find("schema").get("path")
    result = {}
    for schema in tree.iter("schema"):
        path = schema.get("path")
        group = path.removeprefix(root_path).strip("/").replace("/", ".")
        for key in schema.findall("key"):
            choices = [c.get("value") for c in key.iter("choice")]
            rng = key.find("range")
            name = f"{group}.{key.get('name')}" if group else key.get("name")
            result[name] = dict(
                group=group or "settings",
                key=key.get("name"),
                type=key.get("type"),
                default=(key.findtext("default") or "").strip("'"),
                summary=(key.findtext("summary") or "").strip(),
                choices=choices,
                range=(rng.get("min"), rng.get("max")) if rng is not None else None,
            )
    return result


def write_settings():
    keys = schema_settings()
    listed = {name for _, names in SECTIONS for name in names}
    missing = sorted(set(keys) - listed)
    unknown = sorted(listed - set(keys))
    if missing:
        print("warning: settings not placed in a section:", ", ".join(missing), file=sys.stderr)
    if unknown:
        print("warning: sections name settings that do not exist:", ", ".join(unknown), file=sys.stderr)
    parts = []
    for title, names in SECTIONS:
        slug = re.sub(r"[^a-z]+", "-", title.lower()).strip("-")
        parts.append(f'<h2 id="{slug}">{title}</h2>\n<div class="table-wrap"><table>\n<thead><tr><th>Setting</th><th>Default</th><th>Values</th><th>What it does</th></tr></thead>\n<tbody>')
        for name in names:
            info = keys.get(name)
            if not info:
                continue
            if info["choices"]:
                values = ", ".join(f"<code>{esc(c)}</code>" for c in info["choices"])
            elif info["range"]:
                values = f"{info['range'][0]} to {info['range'][1]}"
            else:
                values = {"b": "on or off", "i": "whole number", "d": "number", "s": "text", "as": "list", "ai": "list", "(sb)": "text and on/off"}.get(info["type"], esc(info["type"]))
            default = info["default"]
            if info["type"] == "b":
                default = "on" if default == "true" else "off"
            default = f"<code>{esc(default)}</code>" if default not in ("on", "off") else default
            if default == "<code></code>":
                default = '<span class="muted">empty</span>'
            dotted = f"{info['group']}.{info['key']}"
            parts.append(
                f'<tr><td><code>{esc(dotted)}</code><br><span class="muted">{esc(info["key"])}</span></td><td>{default}</td><td>{values}</td><td>{esc(info["summary"])}</td></tr>'
            )
        parts.append("</tbody></table></div>")
    (out / "_settings.html").write_text("\n".join(parts) + "\n")
    return len(keys)


if __name__ == "__main__":
    print(f"{write_keybindings()} actions, {write_settings()} settings")
