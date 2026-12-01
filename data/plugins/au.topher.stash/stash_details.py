"""Everything Stash knows of a scene or an image, as titled groups of names and values.

What there is to ask for is read from the server's own schema, so every field the server's version has is shown,
including ones added after this plugin was written. A thing that belongs to the file (its files, markers, addresses
and so on) is asked for in full. A thing it is only related to (a performer, a studio, a tag) is asked for by name,
since the rest describes that thing and not this file.
"""

import re
import urllib.parse
from datetime import datetime

# Things a file is related to, which are shown by name.
RELATED = {
    "BasicFile", "Folder", "Gallery", "Group", "Image", "Movie", "Performer", "Scene", "Studio", "Tag",
}
# What names a related thing.
NAMING = ("id", "name", "title", "disambiguation", "basename", "path")
# How far into the things inside a file the query goes.
DEPTH = 3

SCHEMA = """
query {
  __schema {
    types {
      kind
      name
      possibleTypes { name }
      fields { name args { defaultValue type { kind } } type { ...Wrapped } }
    }
  }
}
fragment Wrapped on __Type { kind name ofType { kind name ofType { kind name ofType { kind name } } } }
"""


def named(type_reference):
    """The type inside any lists and non-null marks."""
    while type_reference.get("ofType"):
        type_reference = type_reference["ofType"]
    return type_reference


def askable(field):
    """Whether a field can be asked for without giving it anything."""
    return not any(
        argument["type"]["kind"] == "NON_NULL" and argument.get("defaultValue") is None
        for argument in field.get("args") or []
    )


def selection(types, type_name, seen, depth, alias=""):
    """The fields to ask of a ``type_name``. With ``alias``, each is renamed to start with it, so that the same name in
    two members of a union cannot clash."""
    chosen = []
    for field in types[type_name].get("fields") or []:
        if not askable(field):
            continue
        name = field["name"]
        written = f"{alias}{name}: {name}" if alias else name
        inner = named(field["type"])
        if inner["kind"] in ("SCALAR", "ENUM"):
            chosen.append(written)
            continue
        body = nested(types, inner, seen | {type_name}, depth - 1)
        if body:
            chosen.append(f"{written} {{ {body} }}")
    return " ".join(chosen)


def nested(types, reference, seen, depth):
    """What to ask inside a field that holds a thing of its own, or nothing if it is not to be gone into."""
    type_name, kind = reference["name"], reference["kind"]
    if type_name in RELATED:
        fields = [
            field["name"]
            for field in types[type_name].get("fields") or []
            if field["name"] in NAMING and named(field["type"])["kind"] in ("SCALAR", "ENUM") and askable(field)
        ]
        return " ".join(["__typename", *fields]) if fields else ""
    if depth < 0 or type_name in seen:
        return ""
    if kind in ("UNION", "INTERFACE"):
        members = []
        for member in types[type_name].get("possibleTypes") or []:
            name = member["name"]
            body = selection(types, name, seen | {type_name}, depth, alias=f"{name}__")
            if body:
                members.append(f"... on {name} {{ {body} }}")
        return " ".join(["__typename", *members]) if members else ""
    body = selection(types, type_name, seen, depth)
    return f"__typename {body}" if body else ""


def item_query(query, type_name, operation):
    """The query that asks everything of one item, found by ``operation``. ``query`` runs a query on the server."""
    types = {described["name"]: described for described in query(SCHEMA, {})["__schema"]["types"]}
    body = selection(types, type_name, set(), DEPTH)
    return f"query($id: ID) {{ {operation}(id: $id) {{ {body} }} }}"


# ---- Showing the answer

WORDS = {"id": "ID", "ids": "IDs", "url": "URL", "urls": "URLs", "md5": "MD5", "oshash": "OSHash", "phash": "PHash",
         "vtt": "VTT", "webp": "WebP", "o": "O"}
DURATIONS = {"duration", "resume_time", "play_duration", "seconds", "end_seconds"}


def label(name):
    """A field's name as people read it."""
    words = re.sub(r"([a-z])([A-Z])", r"\1 \2", name).replace("_", " ").split()
    if words == ["rating100"]:
        return "Rating"
    text = " ".join(WORDS.get(word.lower(), word.lower()) for word in words)
    return text[:1].upper() + text[1:]


def empty(value):
    return value is None or value == "" or value == [] or value == {}


def clock(seconds):
    whole = int(seconds)
    fraction = f"{seconds - whole:.3f}"[1:].rstrip("0").rstrip(".")
    hours, minutes = whole // 3600, whole % 3600 // 60
    return f"{hours}:{minutes:02}:{whole % 60:02}{fraction}"


def byte_count(count):
    amount, units = float(count), ["bytes", "kB", "MB", "GB", "TB"]
    unit = 0
    while amount >= 1000 and unit < len(units) - 1:
        amount /= 1000
        unit += 1
    return f"{count:,} bytes" if unit == 0 else f"{amount:.1f} {units[unit]} ({count:,} bytes)"


def hide_key(text, key):
    """``text`` without the API key, which Stash puts in the addresses it gives."""
    if text.startswith(("http://", "https://")):
        parts = urllib.parse.urlsplit(text)
        query = [pair for pair in parts.query.split("&") if pair and not pair.lower().startswith("apikey=")]
        text = urllib.parse.urlunsplit(parts._replace(query="&".join(query)))
    return text.replace(key, "(API key)") if key else text


def scalar(name, value, key):
    """One value as text, written as the field it is in calls for."""
    if isinstance(value, bool):
        return "Yes" if value else "No"
    if isinstance(value, (int, float)):
        if name in DURATIONS:
            return clock(value)
        if name == "size":
            return byte_count(int(value))
        if name == "bit_rate":
            return f"{value / 1_000_000:.2f} Mb/s"
        if name == "frame_rate":
            return f"{round(value, 3):g} fps"
        if name == "rating100":
            return f"{value} / 100"
        return str(value)
    text = str(value)
    # A date with a time, shown in this computer's time zone.
    if re.match(r"\d{4}-\d\d-\d\dT\d\d:\d\d", text):
        try:
            when = datetime.fromisoformat(text.replace("Z", "+00:00"))
            return when.astimezone().strftime("%Y-%m-%d %H:%M:%S")
        except (OverflowError, ValueError):
            pass
    return hide_key(text, key)


def is_related(value):
    return isinstance(value, dict) and value.get("__typename") in RELATED


def title_of(thing):
    """A related thing in a line: what it is called, and its id."""
    name = thing.get("name") or thing.get("title") or thing.get("path") or thing.get("basename") or "Untitled"
    if thing.get("disambiguation"):
        name = f"{name} ({thing['disambiguation']})"
    return f"{name} [{thing['id']}]" if thing.get("id") else str(name)


def unaliased(thing):
    """A member of a union with the names its fields were asked under put back."""
    return {name.split("__", 1)[1] if "__" in name.lstrip("_") else name: value for name, value in thing.items()}


def rows(name, value, key, prefix=""):
    """The rows that show ``value``, the field ``name``."""
    title = prefix + label(name)
    if empty(value):
        return []
    if is_related(value):
        return [(title, title_of(value))]
    if isinstance(value, dict):
        value = unaliased(value)
        value.pop("__typename", None)
        found = []
        for inner, held in value.items():
            found += rows(inner, held, key, f"{title} › ")
        return found
    if isinstance(value, list):
        if all(is_related(item) for item in value):
            return [(title, "\n".join(title_of(item) for item in value))]
        if not any(isinstance(item, (dict, list)) for item in value):
            return [(title, "\n".join(scalar(name, item, key) for item in value if not empty(item)))]
        # A fingerprint is a kind and its value.
        if all(isinstance(item, dict) and set(item) <= {"__typename", "type", "value"} for item in value):
            return [(f"{title} › {item.get('type')}", str(item.get("value"))) for item in value]
        found = []
        for number, item in enumerate(value, 1):
            found += rows(name, item, key, f"{prefix}{number}. ") if isinstance(item, dict) else []
        return found
    return [(title, scalar(name, value, key))]


def describe_item(type_name, item, key):
    """The groups that show ``item``: one for its own fields, and one for each thing held inside it."""
    own, groups = [], []
    for name, value in item.items():
        if name == "__typename" or empty(value):
            continue
        if name == "custom_fields" and isinstance(value, dict):
            # The names are the user's own, so they are shown as they are.
            fields = [(field, scalar(field, held, key)) for field, held in value.items() if not empty(held)]
            groups.append((label(name), fields))
            continue
        members = value if isinstance(value, list) else [value]
        inside = [member for member in members if isinstance(member, dict) and not is_related(member)]
        if not inside:
            own += rows(name, value, key)
            continue
        for number, member in enumerate(inside, 1):
            member = unaliased(member)
            kind = member.pop("__typename", None)
            held = [("Type", kind)] if kind and name.endswith("files") else []
            for inner, inner_value in member.items():
                held += rows(inner, inner_value, key)
            title = label(name)
            if isinstance(value, list):
                title = f"{title.removesuffix('s')} {number}" if len(inside) > 1 else title.removesuffix("s")
            if held:
                groups.append((title, held))
    return [(type_name, own), *groups] if own else groups
