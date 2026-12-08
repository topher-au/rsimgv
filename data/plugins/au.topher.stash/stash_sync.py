"""Keeps what rsimgv holds of how a file was watched in step with the scene of a Stash server.

A file is matched to a scene by its oshash. If the server has none with that hash, the scene whose file is at the same
path, and the same size, is taken. If several scenes share the hash, the one with the file's path is taken, and then
the one with its MD5. A file that is still not told apart is left alone.

Three things are kept in step: the rating, the time each view happened, and the time spent watching. Each is merged
from three versions: what rsimgv holds, what the server holds, and what both held when they were last in step, which is
kept in ``sync.json`` beside the plugin's settings. So a change made on one side reaches the other, a play added on
either side is on both, and a play taken away on one is taken away on the other. When both sides rated a scene
differently since they were last in step, the server's rating is kept.
"""

import hashlib
import json
import os
import struct
import threading
from datetime import datetime, timezone

import rsimgv

# How much of each end of a file its oshash covers.
HASH_CHUNK = 64 * 1024
# The longest a lookup of the files that are not on the server is remembered, in files.
MAX_KNOWN = 10_000
# Less than this much watched time is not worth sending.
MIN_SECONDS = 0.5

SCENE_FIELDS = "id rating100 play_duration play_history files { path size fingerprints { type value } }"


def oshash_of(file, size):
    """The oshash of ``file``, which is ``size`` bytes long, worked out as Stash does: the size, plus every
    little-endian 64-bit word of the first and last 64 KiB, wrapping at 64 bits. A shorter file is covered by as many
    whole words as it has. ``None`` for a file too short to have one, or one that cannot be read in full."""
    if size <= 8:
        return None
    chunk = min(size, HASH_CHUNK) // 8 * 8
    total = size
    for offset in (0, size - chunk):
        file.seek(offset)
        data = file.read(chunk)
        if len(data) != chunk:
            return None
        total += sum(struct.unpack(f"<{chunk // 8}Q", data))
    return total & 0xFFFFFFFFFFFFFFFF


def md5_of(file):
    digest = hashlib.md5()
    for block in iter(lambda: file.read(1024 * 1024), b""):
        digest.update(block)
    return digest.hexdigest()


def to_seconds(text):
    """A time the server gives, as whole seconds since the epoch."""
    return int(datetime.fromisoformat(text.replace("Z", "+00:00")).timestamp())


def to_stamp(seconds):
    """Whole seconds since the epoch, as the time the server is given."""
    return datetime.fromtimestamp(seconds, timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def merge_rating(base, local, server):
    """The rating once both sides are in step. A side that did not change since ``base`` follows the other, and if both
    changed, the server's is kept."""
    if local == server or local == base:
        return server
    if server == base:
        return local
    return server


def merge_plays(base, local, server):
    """The set of times of plays once both sides are in step: every play either side added, less every play either side
    took away since ``base``."""
    base, local, server = set(base or ()), set(local), set(server)
    removed = (base - local) | (base - server)
    return (base | local | server) - removed


def merge_seconds(base, local, server):
    """The time watched once both sides are in step: what it was, plus what each side added since."""
    base = base or 0.0
    return base + max(local - base, 0.0) + max(server - base, 0.0)


def merge(base, local, server):
    """The state each side is brought to. ``local`` and ``server`` are dictionaries with ``rating``, ``plays`` (a
    collection of times in whole seconds) and ``seconds``; ``base`` is the same, or None for two sides never in step."""
    base = base or {}
    return {
        "rating": merge_rating(base.get("rating"), local["rating"], server["rating"]),
        "plays": sorted(merge_plays(base.get("plays"), local["plays"], server["plays"])),
        "seconds": merge_seconds(base.get("seconds"), local["seconds"], server["seconds"]),
    }


def changes_for(local, merged, views):
    """The ``history.set`` parameters that bring rsimgv from ``local`` to ``merged``, or {} if it is there already.
    ``views`` is how many views rsimgv counts, some of which may have no time to show."""
    changes = {}
    if merged["rating"] != local["rating"]:
        changes["rating"] = merged["rating"]
    if set(merged["plays"]) != set(local["plays"]):
        # A view with no time recorded, from before times were kept, stays counted.
        untimed = max(views - len(local["plays"]), 0)
        changes["plays"] = merged["plays"]
        changes["views"] = len(merged["plays"]) + untimed
    if abs(merged["seconds"] - local["seconds"]) >= MIN_SECONDS:
        changes["watched_seconds"] = merged["seconds"]
    return changes


class StashSync:
    """Brings the history of the file the viewer shows, and of each file that is watched, in step with the server."""

    def __init__(self, server, config, state_path, scene_of_uri):
        self.server = server
        self.enabled = bool(config.get("sync", True)) and bool(server.base)
        self.poll_seconds = int(config.get("poll_seconds") or 0)
        self.state_path = state_path
        # Finds the scene a ``stash:///`` address is, as ``(kind, id)``, or None for another address.
        self.scene_of_uri = scene_of_uri
        self.lock = threading.Lock()
        self.busy = set()
        self.again = set()
        # The scene each file is, by its place and size and time, with None for a file the server does not know.
        self.known = {}
        self.shown = None
        self.timer = None
        self.stopped = False
        self.base = self.load()
        self.warned = False

    # ---- Starting and stopping

    def start(self):
        if self.enabled and self.poll_seconds > 0:
            self.timer = rsimgv.ui.timeout_add(self.poll_seconds * 1000, self.poll)

    def stop(self):
        self.stopped = True
        if self.timer is not None:
            rsimgv.ui.source_remove(self.timer)
            self.timer = None

    def poll(self):
        if self.shown:
            self.request(self.shown)
        return not self.stopped

    # ---- Events

    def on_event(self, name, data):
        if not self.enabled or self.stopped:
            return
        where = data.get("path") or data.get("uri")
        if name in ("viewer.item_changed", "viewer.opened"):
            self.shown = where
        elif name == "viewer.closed":
            self.shown = None
            return
        if where and name in ("viewer.item_changed", "viewer.opened", "history.changed"):
            self.request(where)

    def request(self, where):
        """Starts bringing the file at ``where`` in step, or does so again when the one under way is done."""
        with self.lock:
            if where in self.busy:
                self.again.add(where)
                return
            self.busy.add(where)
        try:
            local = rsimgv.host.call("history.get", {"path": where})
        except Exception:
            # Not a file with a history, such as a folder.
            self.release(where)
            return
        threading.Thread(target=self.work, args=(where, local), daemon=True).start()

    def release(self, where):
        """Ends the sync of ``where``, and starts another if one was asked for meanwhile."""
        with self.lock:
            self.busy.discard(where)
            repeat = where in self.again
            self.again.discard(where)
        if repeat:
            self.request(where)

    def work(self, where, local):
        try:
            outcome = self.sync(where, local)
        except Exception as exc:
            outcome = None
            self.warn(exc)
        rsimgv.ui.idle_add(lambda: self.finish(where, local, outcome))

    def finish(self, where, local, outcome):
        """Applies to rsimgv what the server brought, on the main thread."""
        if outcome is not None and not self.stopped:
            try:
                now = rsimgv.host.call("history.get", {"path": where})
                if self.state_of(now) != self.state_of(local):
                    # Watched or rated meanwhile: the next round starts from what it is now.
                    with self.lock:
                        self.again.add(where)
                else:
                    if outcome["changes"]:
                        rsimgv.host.call("history.set", {"path": where, **outcome["changes"]})
                    self.base[outcome["key"]] = outcome["state"]
                    self.save()
            except Exception as exc:
                self.warn(exc)
        self.release(where)

    def warn(self, exc):
        rsimgv.host.log("warning", f"Stash sync: {exc}")
        if not self.warned:
            self.warned = True
            rsimgv.ui.idle_add(lambda: rsimgv.notify(f"Stash sync: {exc}", level="warning"))

    # ---- Syncing

    @staticmethod
    def state_of(history):
        return {"rating": history["rating"], "plays": set(history["plays"]), "seconds": float(history["watched_seconds"])}

    def sync(self, where, history):
        """Merges the file's history with its scene's, sends what the server lacks, and gives what rsimgv lacks as
        ``{"key", "state", "changes"}``. None if the server has no scene for the file. Runs on a worker thread."""
        scene_id = self.find_scene(where)
        if scene_id is None:
            return None
        scene = self.server.query(
            f"query($id: ID) {{ findScene(id: $id) {{ {SCENE_FIELDS} }} }}", {"id": scene_id})["findScene"]
        if scene is None:
            return None
        stamps = {to_seconds(time): time for time in scene.get("play_history") or []}
        server = {"rating": scene.get("rating100") or None, "plays": set(stamps), "seconds": float(scene.get("play_duration") or 0)}
        local = self.state_of(history)
        key = f"{self.server.base}|{scene_id}"
        merged = merge(self.base.get(key), local, server)
        self.send(scene_id, server, merged, stamps)
        state = {"rating": merged["rating"], "plays": merged["plays"], "seconds": merged["seconds"]}
        return {"key": key, "state": state, "changes": changes_for(local, merged, history["views"])}

    def send(self, scene_id, server, merged, stamps):
        """Brings the scene on the server to ``merged``."""
        if merged["rating"] != server["rating"]:
            self.server.query(
                "mutation($input: SceneUpdateInput!) { sceneUpdate(input: $input) { id } }",
                {"input": {"id": scene_id, "rating100": merged["rating"]}})
        added = sorted(set(merged["plays"]) - server["plays"])
        if added:
            self.server.query(
                "mutation($id: ID!, $times: [Timestamp!]) { sceneAddPlay(id: $id, times: $times) { count } }",
                {"id": scene_id, "times": [to_stamp(time) for time in added]})
        taken = sorted(server["plays"] - set(merged["plays"]))
        if taken:
            # The server is given its own spelling of each time.
            self.server.query(
                "mutation($id: ID!, $times: [Timestamp!]) { sceneDeletePlay(id: $id, times: $times) { count } }",
                {"id": scene_id, "times": [stamps[time] for time in taken]})
        more = merged["seconds"] - server["seconds"]
        if more >= MIN_SECONDS:
            self.server.query(
                "mutation($id: ID!, $duration: Float) { sceneSaveActivity(id: $id, playDuration: $duration) }",
                {"id": scene_id, "duration": more})

    # ---- Finding the scene

    def find_scene(self, where):
        """The id of the scene that the file at ``where`` is, or None. A ``stash:///`` address names its scene."""
        named = self.scene_of_uri(where)
        if named is not None:
            return named[1] if named[0] == "s" else None
        if where.startswith("/"):
            found = os.stat(where)
            size, stamp = found.st_size, found.st_mtime_ns
        else:
            found = rsimgv.vfs.stat(where)
            size, stamp = found.get("size") or 0, found.get("modified")
        key = (where, size, stamp)
        with self.lock:
            if key in self.known:
                return self.known[key]
        scene_id = self.match(where, size)
        with self.lock:
            if len(self.known) >= MAX_KNOWN:
                self.known.clear()
            self.known[key] = scene_id
        return scene_id

    def open_file(self, where):
        return open(where, "rb") if where.startswith("/") else rsimgv.vfs.open(where)

    def scenes(self, criterion):
        """The scenes that meet ``criterion``, which is a field of the scene filter."""
        query = f"query($filter: FindFilterType, $criteria: SceneFilterType) {{ findScenes(filter: $filter, scene_filter: $criteria) {{ scenes {{ {SCENE_FIELDS} }} }} }}"
        return self.server.query(query, {"filter": {"per_page": 25}, "criteria": criterion})["findScenes"]["scenes"]

    def match(self, where, size):
        """The id of the one scene that is the file at ``where``, which is ``size`` bytes long, or None."""
        file = self.open_file(where)
        try:
            found = oshash_of(file, size)
            candidates = []
            if found is not None:
                candidates = self.scenes({"oshash": {"value": f"{found:016x}", "modifier": "EQUALS"}})
            if len(candidates) > 1:
                candidates = self.narrow(where, file, candidates)
        finally:
            file.close()
        if not candidates and where.startswith("/"):
            candidates = [scene for scene in self.scenes({"path": {"value": where, "modifier": "EQUALS"}})
                          if any(held.get("size") == size for held in scene["files"])]
        return candidates[0]["id"] if len(candidates) == 1 else None

    @staticmethod
    def narrow(where, file, candidates):
        """The scenes among ``candidates`` of the same oshash that are this file: the ones with a file at its path, and
        if that does not settle it, the ones with its MD5."""
        at_path = [scene for scene in candidates if any(held.get("path") == where for held in scene["files"])]
        if len(at_path) == 1:
            return at_path
        candidates = at_path or candidates
        file.seek(0)
        digest = md5_of(file)
        return [scene for scene in candidates
                if any(print_.get("type") == "md5" and print_.get("value") == digest
                       for held in scene["files"] for print_ in held.get("fingerprints") or [])]

    # ---- What was last in step

    def load(self):
        try:
            with open(self.state_path, encoding="utf-8") as file:
                return json.load(file)
        except FileNotFoundError:
            return {}
        except (OSError, ValueError) as exc:
            rsimgv.host.log("warning", f"Stash sync: could not read {self.state_path}: {exc}")
            return {}

    def save(self):
        temporary = f"{self.state_path}.tmp"
        with open(temporary, "w", encoding="utf-8") as file:
            json.dump(self.base, file)
        os.replace(temporary, self.state_path)
