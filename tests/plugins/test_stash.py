"""Tests for the Stash Browser plugin's logic. They use no server, network or window.

Run with: python3 -m unittest discover -s tests/plugins
"""

import importlib.util
import os
import sys
import tempfile
import types
import unittest
import urllib.parse
from pathlib import Path

# The plugin imports the host's module, which exists only inside rsimgv.
sys.modules.setdefault("rsimgv", types.ModuleType("rsimgv"))
sys.dont_write_bytecode = True

_PATH = Path(__file__).resolve().parents[2] / "data" / "plugins" / "au.topher.stash" / "plugin.py"
_SPEC = importlib.util.spec_from_file_location("stash_plugin", _PATH)
stash = importlib.util.module_from_spec(_SPEC)
_SPEC.loader.exec_module(stash)


def scene(path, size):
    return {
        "id": "7",
        "title": "A / title",
        "files": [{"path": path, "basename": os.path.basename(path), "size": size}],
        "paths": {"stream": "http://internal:1/scene/7/stream"},
    }


class ClientTests(unittest.TestCase):
    def test_url_is_normalised(self):
        self.assertEqual(stash.Client(" host:9999/graphql/ ", "", 5).url, "http://host:9999")
        with self.assertRaises(stash.StashError):
            stash.Client("file:///tmp", "", 5)

    def test_media_urls_move_to_the_configured_server(self):
        client = stash.Client("https://stash.example", "key", 5)
        self.assertEqual(client.media_url("http://elsewhere/image/1?t=2"), "https://stash.example/image/1?t=2")

    def test_stream_url_carries_the_key_once(self):
        client = stash.Client("http://host", "a&b", 5)
        for url in ("http://x/s", "http://x/s?apikey=a%26b"):
            query = urllib.parse.urlsplit(client.stream_url(url)).query
            self.assertEqual(urllib.parse.parse_qsl(query), [("apikey", "a&b")])

    def test_find_sends_the_scope_and_search(self):
        client = stash.Client("http://host", "", 5)
        sent = {}

        def query(document, variables):
            sent.update(variables)
            return {"findScenes": {"count": 3, "scenes": [{"id": "1"}]}}

        client.query = query
        view = stash.View(("scenes",), "scenes", ("tags", "4", "Tag"))
        view.search = "word"
        self.assertEqual(client.find(stash.KINDS["scenes"], view, 2, 10), ([{"id": "1"}], 3))
        self.assertEqual(sent["item_filter"], {"tags": {"value": ["4"], "modifier": "INCLUDES", "depth": 0}})
        self.assertEqual((sent["filter"]["page"], sent["filter"]["q"]), (2, "word"))


class FileTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = directory.name
        self.video = os.path.join(self.root, "clip.mkv")
        Path(self.video).write_bytes(b"1234")

    def job(self, targets, as_set=False):
        config = dict(stash.DEFAULTS, path_map=f"/data={self.root}")
        client = stash.Client("http://host", "secret", 5)
        return stash.Job(client, config, targets, os.path.join(self.root, "cache"), as_set)

    def test_local_files_need_a_matching_size(self):
        mapping = stash.parse_path_map(f"/data={self.root}")
        self.assertEqual(stash.local_file("/data/clip.mkv", 4, mapping), self.video)
        self.assertIsNone(stash.local_file("/data/clip.mkv", 5, mapping))
        self.assertIsNone(stash.local_file("/database/clip.mkv", 4, mapping))

    def test_safe_names_fit_a_filesystem(self):
        name = stash.safe_name("../" + "é" * 300, " [1].mp4")
        self.assertNotIn("/", name)
        self.assertFalse(name.startswith("."))
        self.assertLessEqual(len(name.encode("utf-8")), 200)

    def test_a_local_scene_opens_in_place(self):
        target = stash.Target("scenes", scene("/data/clip.mkv", 4))
        self.assertEqual(self.job([target]).run(lambda *_: None), (self.video, []))

    def test_a_remote_scene_becomes_a_private_stream_file(self):
        target = stash.Target("scenes", scene("/remote/clip.mkv", 4))
        path, errors = self.job([target]).run(lambda *_: None)
        self.assertEqual(errors, [])
        self.assertTrue(path.endswith("A _ title [7].mp4"))
        self.assertEqual(os.stat(path).st_mode & 0o777, 0o600)
        self.assertIn("http://host/scene/7/stream?apikey=secret", Path(path).read_text())

    def test_a_set_links_local_files_and_keeps_the_originals(self):
        target = stash.Target("scenes", scene("/data/clip.mkv", 4))
        for _ in range(2):
            path, errors = self.job([target], as_set=True).run(lambda *_: None)
            self.assertEqual(errors, [])
            self.assertTrue(os.path.islink(path))
            self.assertEqual(len(os.listdir(os.path.dirname(path))), 1)
        self.assertEqual(Path(self.video).read_bytes(), b"1234")


if __name__ == "__main__":
    unittest.main()
