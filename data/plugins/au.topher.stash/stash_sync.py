"""Sends what rsimgv holds of how a file was watched to the scene of a Stash server.

What rsimgv holds is the truth for the time of each of its views, the time spent watching it and whether it is a
favourite: those are sent to the scene that is the file, replacing whatever the server holds, a play the server has
and rsimgv does not is taken away there, and the time watched on the server becomes the time rsimgv holds. Nothing
of those is ever read back into rsimgv, so a change made in Stash is replaced by rsimgv's next time the file is
opened, watched, rated or favourited, or at the next polling of the file in the viewer.

A rating is the exception: it is kept the same on both sides where either side changed it. The last rating the two
sides agreed on is remembered while rsimgv runs. If the server's rating has moved from that agreement and the local
one has not, the server's rating is brought here instead of being replaced; if the local one has moved, it is sent
there as before. The first time a scene is synced in a run there is no agreement to compare with, so the server's
rating is taken unless a rating was changed here after the scene last changed there. An explicit export still sends
what rsimgv holds, rating included. A favourite is held on a scene as a tag named ``Favourite``, created in Stash if
the server has none, as scenes have no favourite flag of their own.

A file is matched to a scene by its oshash. If the server has none with that hash, the scene whose file is at the same
path, and the same size, is taken. If several scenes share the hash, the one with the file's path is taken, and then
the one with its MD5. A file that is still not told apart is left alone.
"""

import hashlib
import os
import struct
import threading
import time
from datetime import datetime, timezone

import rsimgv

# How much of each end of a file its oshash covers.
HASH_CHUNK = 64 * 1024
# The longest a lookup of the files that are not on the server is remembered, in files.
MAX_KNOWN = 10_000
# Less than this much of a difference in watched time is not worth sending.
MIN_SECONDS = 0.5
# The tag a favourite scene carries in Stash.
FAVOURITE_TAG = "Favourite"

SCENE_FIELDS = "id rating100 updated_at play_duration play_history tags { id name } files { path size fingerprints { type value } }"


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


class StashSync:
    """Sends the history of the file the viewer shows, of each file that is watched, rated or favourited, and on
    request of every file rsimgv holds history or a favourite for, to its scene on the server."""

    def __init__(self, server, config, scene_of_uri):
        self.server = server
        self.enabled = bool(config.get("sync", True)) and bool(server.base)
        self.poll_seconds = int(config.get("poll_seconds") or 0)
        # Finds the scene a ``stash:///`` address is, as ``(kind, id)``, or None for another address.
        self.scene_of_uri = scene_of_uri
        self.lock = threading.Lock()
        self.busy = set()
        self.again = set()
        # The scene each file is, by its place and size and time, with None for a file the server does not know.
        self.known = {}
        # The rating each scene and this side last agreed on, by scene id, remembered while rsimgv runs. A scene
        # whose rating here still matches it while the server's has moved was rated on the server, and is brought
        # here; one whose rating here has moved from it was rated here, and is sent there.
        self.agreed_ratings = {}
        # When each file's history last changed here, by place. A first sync of a scene takes the server's rating
        # unless the file's history changed here after the scene last changed there.
        self.changed_here = {}
        # The id of the ``Favourite`` tag on the server, once it has been looked up or made.
        self.tag_lock = threading.Lock()
        self.favourite_tag = None
        self.exporting = False
        self.shown = None
        self.timer = None
        self.stopped = False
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
        if where and name == "history.changed":
            with self.lock:
                self.changed_here[where] = time.time()
        if where and name in ("viewer.item_changed", "viewer.opened", "history.changed", "favourites.changed"):
            self.request(where)

    def snapshot(self, where):
        """What rsimgv holds of the file at ``where``: its rating, plays, seconds watched and favourite. Runs on the
        main thread, as ``host.call`` does."""
        history = rsimgv.host.call("history.get", {"path": where})
        favourites = rsimgv.host.call("favourites.get", {"paths": [where]}).get("favourites") or []
        favourite = bool(favourites and favourites[0].get("favourite"))
        return self.state_of(history, favourite)

    @staticmethod
    def state_of(history, favourite=False):
        return {
            "rating": history.get("rating"),
            "plays": set(history.get("plays") or ()),
            "seconds": float(history.get("watched_seconds") or 0),
            "favourite": favourite,
        }

    def request(self, where):
        """Starts sending the file at ``where`` to its scene, or does so again when the one under way is done."""
        with self.lock:
            if where in self.busy:
                self.again.add(where)
                return
            self.busy.add(where)
        try:
            local = self.snapshot(where)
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
            self.sync(where, local)
        except Exception as exc:
            self.warn(exc)
        rsimgv.ui.idle_add(lambda: self.finish(where, local))

    def finish(self, where, local):
        """Starts another round if the file changed while it was being sent, so what is sent last is what rsimgv holds
        now."""
        if not self.stopped:
            try:
                if self.snapshot(where) != local:
                    with self.lock:
                        self.again.add(where)
            except Exception:
                pass
        self.release(where)

    def warn(self, exc):
        rsimgv.host.log("warning", f"Stash sync: {exc}")
        if not self.warned:
            self.warned = True
            rsimgv.ui.idle_add(lambda: rsimgv.notify(f"Stash sync: {exc}", level="warning"))

    # ---- Exporting everything

    def export_all(self):
        """Starts sending everything rsimgv holds — the history of every watched file and every favourite — to the
        scene that matches each file. Runs on the main thread, and does its work on a worker."""
        if self.stopped or not self.server.base:
            rsimgv.notify("Stash sync: no Stash server is set", level="warning")
            return
        with self.lock:
            if self.exporting:
                rsimgv.notify("Stash export: already exporting")
                return
            self.exporting = True
        try:
            histories = rsimgv.host.call("history.list").get("history") or []
            favourites = set(rsimgv.host.call("favourites.list").get("paths") or ())
            candidates = {}
            for history in histories:
                where = history.get("path")
                if where:
                    candidates[where] = self.state_of(history, where in favourites)
            for where in favourites:
                if where not in candidates:
                    # A favourite of a file never watched has no history to list: ask for what little it has.
                    try:
                        candidates[where] = self.snapshot(where)
                    except Exception:
                        candidates[where] = {"rating": None, "plays": set(), "seconds": 0.0, "favourite": True}
        except Exception as exc:
            with self.lock:
                self.exporting = False
            self.warn(exc)
            return
        rsimgv.notify(f"Stash export: sending {len(candidates)} files to {self.server.base}")
        threading.Thread(target=self.export_work, args=(candidates,), daemon=True).start()

    def export_work(self, candidates):
        sent = skipped = failed = 0
        done = set()
        total = len(candidates)
        for index, (where, local) in enumerate(candidates.items()):
            if self.stopped:
                break
            try:
                scene_id = self.find_scene(where)
            except Exception as exc:
                failed += 1
                rsimgv.host.log("warning", f"Stash export: {where}: {exc}")
                scene_id = None
            if scene_id is None:
                skipped += 1
            elif str(scene_id) in done:
                # Another path for the same scene, such as a copy of the same file, was already sent.
                skipped += 1
            else:
                try:
                    if self.sync(where, local, scene_id, from_export=True):
                        sent += 1
                        done.add(str(scene_id))
                    else:
                        skipped += 1
                except Exception as exc:
                    failed += 1
                    rsimgv.host.log("warning", f"Stash export: {where}: {exc}")
            if (index + 1) % 100 == 0:
                rsimgv.ui.idle_add(
                    lambda index=index + 1: rsimgv.notify(f"Stash export: {index} of {total} files looked at")
                )
        with self.lock:
            self.exporting = False
        message = f"Stash export: sent {sent} of {total} files to {self.server.base}"
        if skipped:
            message += f", {skipped} with no matching scene or already sent"
        if failed:
            message += f", {failed} failed"
        rsimgv.ui.idle_add(lambda: rsimgv.notify(message, level="error" if failed else "info", seconds=10))

    # ---- Sending one file

    def sync(self, where, local, scene_id=None, from_export=False):
        """Brings the scene that is the file at ``where`` to ``local``, save that a rating the server has moved
        since the two sides last agreed, and this side has not, is brought here instead. True if the server has
        such a scene. Runs on a worker thread."""
        if scene_id is None:
            scene_id = self.find_scene(where)
        if scene_id is None:
            return False
        scene = self.server.query(
            f"query($id: ID) {{ findScene(id: $id) {{ {SCENE_FIELDS} }} }}", {"id": scene_id})["findScene"]
        if scene is None:
            return False
        server_rating = scene.get("rating100") or None
        if local["rating"] != server_rating and not from_export and self.server_rating_wins(where, scene_id, local["rating"], scene):
            was = local["rating"]
            local["rating"] = server_rating
            rsimgv.ui.idle_add(lambda: self.import_rating(where, was, server_rating))
        self.push(scene_id, scene, local)
        with self.lock:
            if len(self.agreed_ratings) >= MAX_KNOWN:
                self.agreed_ratings.clear()
            self.agreed_ratings[str(scene_id)] = local["rating"]
        return True

    def server_rating_wins(self, where, scene_id, local_rating, scene):
        """Whether the server's rating should be brought here rather than replaced by ``local_rating``: the two
        sides agreed on a rating and only the server has moved from it, or they have not agreed in this run and
        this file's history did not change here after the scene last changed there."""
        with self.lock:
            agreed_known = str(scene_id) in self.agreed_ratings
            agreed = self.agreed_ratings.get(str(scene_id))
            changed_here = self.changed_here.get(where, 0)
        if agreed_known:
            return agreed == local_rating
        updated = 0
        if scene.get("updated_at"):
            try:
                updated = to_seconds(scene["updated_at"])
            except Exception:
                updated = 0
        return changed_here <= updated

    def import_rating(self, where, was, rating):
        """Sets the rating rsimgv holds of ``where`` to ``rating``, the server's, unless it has been rated here
        since --- the rating it held when the server's was read, ``was``. Runs on the main thread, as the
        ``host.call`` it makes does."""
        try:
            if rsimgv.host.call("history.get", {"path": where}).get("rating") != was:
                return
            rsimgv.host.call("history.set", {"path": where, "rating": rating})
        except Exception as exc:
            self.warn(exc)

    def push(self, scene_id, scene, local):
        """Brings the scene ``scene`` on the server to ``local``: its rating and time watched as one update, its plays
        play by play, and its ``Favourite`` tag if it is a favourite here."""
        stamps = {to_seconds(time): time for time in scene.get("play_history") or []}
        update = {"id": scene_id}
        if local["rating"] != (scene.get("rating100") or None):
            update["rating100"] = local["rating"]
        if abs(local["seconds"] - float(scene.get("play_duration") or 0)) >= MIN_SECONDS:
            update["play_duration"] = local["seconds"]
        if len(update) > 1:
            self.server.query(
                "mutation($input: SceneUpdateInput!) { sceneUpdate(input: $input) { id } }",
                {"input": update})
        added = sorted(local["plays"] - set(stamps))
        if added:
            self.server.query(
                "mutation($id: ID!, $times: [Timestamp!]) { sceneAddPlay(id: $id, times: $times) { count } }",
                {"id": scene_id, "times": [to_stamp(time) for time in added]})
        taken = sorted(set(stamps) - local["plays"])
        if taken:
            # The server is given its own spelling of each time.
            self.server.query(
                "mutation($id: ID!, $times: [Timestamp!]) { sceneDeletePlay(id: $id, times: $times) { count } }",
                {"id": scene_id, "times": [stamps[time] for time in taken]})
        self.push_favourite(scene_id, scene, local["favourite"])

    def push_favourite(self, scene_id, scene, favourite):
        """Adds or takes away the ``Favourite`` tag on the scene, as ``favourite`` here says. Only that tag is
        touched: the scene's other tags stay as they are."""
        tags = scene.get("tags") or []
        present = next((tag for tag in tags if str(tag.get("name") or "").casefold() == FAVOURITE_TAG.casefold()), None)
        if present is None and self.favourite_tag is not None:
            present = next((tag for tag in tags if str(tag.get("id")) == str(self.favourite_tag)), None)
        if favourite and present is None:
            mode, tag_id = "ADD", self.favourite_tag_id()
        elif not favourite and present is not None:
            mode, tag_id = "REMOVE", str(present.get("id"))
        else:
            return
        self.server.query(
            "mutation($input: BulkSceneUpdateInput!) { bulkSceneUpdate(input: $input) { id } }",
            {"input": {"ids": [scene_id], "tag_ids": {"ids": [tag_id], "mode": mode}}})

    def favourite_tag_id(self):
        """The id of the server's ``Favourite`` tag, made there if it has none."""
        with self.tag_lock:
            if self.favourite_tag is not None:
                return self.favourite_tag
            found = self.server.query(
                "query($filter: FindFilterType, $criteria: TagFilterType) { findTags(filter: $filter, tag_filter: $criteria) { tags { id name } } }",
                {"filter": {"per_page": 25},
                 "criteria": {"name": {"value": FAVOURITE_TAG, "modifier": "EQUALS"}}})["findTags"]["tags"]
            match = next((tag for tag in found if tag.get("name") == FAVOURITE_TAG), None) or next(
                (tag for tag in found if str(tag.get("name") or "").casefold() == FAVOURITE_TAG.casefold()), None)
            if match is None:
                match = self.server.query(
                    "mutation($input: TagCreateInput!) { tagCreate(input: $input) { id name } }",
                    {"input": {"name": FAVOURITE_TAG}})["tagCreate"]
            self.favourite_tag = str(match["id"])
            return self.favourite_tag

    # ---- Finding the scene

    def forget(self, where):
        """Drops what was remembered of the scene the file at ``where`` is, so it is matched again."""
        with self.lock:
            for key in [key for key in self.known if key[0] == where]:
                del self.known[key]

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
