# Plugins

rsimgv can load Python plugins that add actions, keybindings, menus, events, sidebar panels and filesystems. The
plugin system is optional at build time (the `python` Cargo feature, on by default; build with
`--no-default-features` to leave it out) and needs Python 3 development headers and PyGObject
(`pygobject-3.0`).

The bundled **LLM Screenshot** plugin is installed with the application. It sends the viewer's current
picture or video frame to an OpenAI-compatible vision model and shows the description in an overlay
notification. Configure it on **Preferences → Plugins**.

## Writing your first plugin

This builds a plugin that shows a notification naming the picture or video in the viewer, and logs each item
the viewer changes to. The reference sections below explain each part.

1. **Make a plugin directory** and point rsimgv at its parent while you develop:

   ```sh
   mkdir -p ~/dev/plugins/com.example.hello
   export RSIMGV_PLUGINS=~/dev/plugins
   ```

2. **Write the manifest**, `~/dev/plugins/com.example.hello/plugin.yaml`:

   ```yaml
   api: 1
   id: com.example.hello
   name: Hello
   version: 0.1.0
   runtime: python
   entry: plugin.py
   startup: on-demand

   events: [viewer.item_changed]

   contributes:
     actions:
       - id: greet
         label: Greet
         description: Say which item the viewer shows.
         scope: view
         default_keys: [ctrl+alt+g]
   ```

   `scope` says where the key works: `global`, `browse`, `view`, `image`, `video`, `playlist` or `tree`.

3. **Write the plugin**, `~/dev/plugins/com.example.hello/plugin.py`:

   ```python
   import rsimgv


   class Plugin:
       def activate(self, host):
           rsimgv.host.log("info", "Hello plugin active")

       def deactivate(self):
           pass

       def invoke_action(self, action, context):
           if action != "greet":
               return
           try:
               info = rsimgv.host.call("view.info")
           except Exception as exc:
               rsimgv.notify(f"Hello: {exc}", level="error")
               return
           rsimgv.notify(f"Viewing {info.get('filename') or 'nothing'}")

       def on_event(self, name, data):
           if name == "viewer.item_changed":
               rsimgv.host.log("info", f"Viewer moved to {data['path']}")
   ```

4. **Run it.** Start `rsimgv` from the shell where you set `RSIMGV_PLUGINS`, with `--verbose` to see the log.
   Open **Preferences → Plugins**: Hello is listed there. Open a picture and press <kbd>Ctrl</kbd>+<kbd>Alt</kbd>+<kbd>G</kbd>. The key can be changed in the
   keybinding editor, where the action is named `plugin.com.example.hello.greet`.

5. **Edit and reload.** Change the notification text and save. With reloading allowed and `plugins.auto-reload` on, the plugin reloads on its own; otherwise send `plugins.reload` over the remote control server. A plugin action
   that raises an error is reported as a window notification.

From here:

- `rsimgv.host.call(method, params)` runs the same methods as the remote control server, such as `view.info`,
  `view.screenshot`, `files.list` and `settings.get`. The methods are listed at the top of `src/services/remote.rs`.
- Add `contributes.settings` to the manifest for options. Read them from the `config.json` beside
  `rsimgv.host.config_path()`, as the bundled plugins do.
- Add `contributes.panels` and `create_panel` for a widget in the sidebar or over the viewer.
- Do slow work, such as network requests, on a thread, and return to the GTK main thread with
  `rsimgv.ui.idle_add`. A plugin that blocks stalls the whole window.
- Use `rsimgv.action_done(result)` if a script driving the app over IPC should wait for the action's result.
- The bundled plugins in `data/plugins/` are complete examples: LLM Screenshot is the smallest.

## Discovery

Plugins are directories containing `plugin.yaml`. They are looked for in:

1. `$RSIMGV_PLUGINS` (a colon-separated list; useful for development)
2. `$XDG_DATA_HOME/rsimgv/plugins` (usually `~/.local/share/rsimgv/plugins`)
3. each `$XDG_DATA_DIRS/rsimgv/plugins`
4. directories in the `plugins.extra-directories` setting

A plugin is off until its id is in `plugins.enabled`: nothing runs until it is switched on. The switch on each row of the Plugins tab (under
Plugins in the preferences) turns a plugin on or off at once and saves the choice there: a disabled plugin's code is
stopped and its panels and menu items are removed, and its keybindings report that it is disabled. The button beside
the switch opens the plugin's settings. Reloading is off by default. The Advanced tab has `plugins.allow-reloading`, which asks for confirmation because
reloading can leak memory or crash the program; only with it on can `plugins.auto-reload` (watch Python plugin files
and manifests and reload when they change) and `plugins.allow-individual-reload` (a reload button on each plugin row)
be turned on. Turning it off turns both off.

## Manifest

```yaml
api: 1
id: com.example.hello
name: Hello
version: 0.1.0
runtime: python
entry: plugin.py
startup: on-demand

events: [folder.navigated, viewer.item_changed]

contributes:
  actions:
    - id: greet
      label: Greet
      description: Say hello to the selected item.
      scope: browse
      default_keys: [ctrl+alt+g]
  menus:
    - menu: main
      label: Greet
      action: greet
  panels:
    - id: response
      slot: sidebar.bottom
      title: Hello
  settings:
    - key: greeting
      label: Greeting
      kind: string
      default: Hello
```

- `api` must be `1`.
- Plugin ids may contain lowercase letters, digits, dots and hyphens.
- Action names become `plugin.<id>.<action>` and can be bound in the keybinding editor. Action ids must be
  unique within a plugin; a manifest that repeats one is rejected.
- `entry` must name a file inside the plugin's own directory (a symlink out of it is rejected).
- `default_keys` are canonicalised through the chord parser (so `Ctrl+P` and `ctrl+p` are the same binding);
  an invalid chord rejects the manifest.
- Panel slots: `sidebar.bottom`, `browse.sidebar`, `browse.header`, `viewer.overlay`, `preferences.plugins`. Only
  `sidebar.bottom`, `browse.sidebar` and `viewer.overlay` are built so far. A `browse.sidebar` panel is in a
  sidebar on the right of the browse view, outside the playlist's, whose width can be dragged. The sidebar is
  open while a panel in it is shown, so a plugin shows or hides its panel with `container.set_visible`. A `viewer.overlay` panel is a card over the viewer's picture, in the
  corner given by `position` (`top-left`, `top-right`, `bottom-left` or `bottom-right`; `top-right` by default).
  The plugin sizes it and can hide it with `container.set_visible`.
- Setting kinds: `string`, `text`, `int`, `bool`, `choice`, `button`. Settings are written to the plugin's own
  `config.json` and shown on the Plugins page. `choice` settings also take `choices`; `int` settings can
  take `min` and `max`. A `button` setting has no value: its row carries a button, labelled `button_label` (or "Run"),
  that runs the action its `action` names, which must be one of the plugin's own. It is left out of `config.json`.

## Python contract

The host imports `entry` and instantiates `create_plugin()` or the `Plugin` class. It then calls:

```python
class Plugin:
    def activate(self, host): ...
    def deactivate(self): ...
    def invoke_action(self, action, context): ...
    def on_event(self, name, data): ...
    def create_panel(self, panel_id, instance_id, container, context): ...
    def panel_destroyed(self, panel_id, instance_id): ...
```

`create_panel` receives a host-owned `Gtk.Box` and appends its widgets to it.

Events and the action context name files by `uri`, and give `path` as well for a local file; `path` is null
otherwise.

`history.changed` is sent when a file's rating or viewing history changes, whether in the viewer or by `history.set`.
Unlike the other events it names the file by `path` alone, in the form `history.get` takes (a local path or a URI), and
holds what `history.get` answers: `hash`, `rating`, `views`, `watched_seconds`, `plays`, `heat` and `heat_part_seconds`.

`favourites.changed` is sent when a file becomes a favourite or stops being one, whether in the viewer, while browsing
or by `favourites.set`. It names the file by `path` alone, in the stored form `favourites.get` takes (the file a
favourites-folder entry stands for), and holds `favourite`, whether it is now one.

## Filesystems

A plugin can serve files under a URI scheme of its own, which rsimgv then browses like any folder: the browse view,
thumbnails, the viewer, the playlist, bookmarks and the remote control all take its locations.

```yaml
contributes:
  filesystems:
    - scheme: zip
      label: Zip archives
      # Files that open as folders of this scheme.
      containers:
        extensions: [zip, cbz]
        content-types: [application/zip, application/vnd.comicbook+zip]
      # Places listed under Locations in the sidebar. An archive reader has none.
      mounts: []
      # mounts: [{label: My Gallery, root: "gallery:///", icon: folder-remote-symbolic}]
```

A scheme is two or more lower-case letters, digits, `+`, `-` or `.`, starting with a letter. `file`, `http`, `https`
and the schemes GIO already serves (`sftp`, `smb`, `trash` and so on) cannot be taken. A scheme must also be unique
across all enabled plugins: a plugin claiming a scheme another plugin already serves is skipped at load, and a
reload that would collide is refused (the running plugin is kept).

When a location of the scheme is first wanted, the plugin is started if need be and `create_filesystem(scheme)` is
called on it. It returns an object with these methods. Every `uri` is a string.

| Method | What it does |
| --- | --- |
| `list(uri)` | **Required.** Returns or yields a dictionary for each file in the folder. |
| `stat(uri)` | **Required.** Returns the dictionary for one file; `name` may be left out. |
| `open(uri)` | **Required.** Returns a binary file object with `read(size)`, `seek(offset, whence)` and `tell()`. |
| `properties(uri)` | More about a file, for its properties window: a list of `(title, [(name, value), ...])` groups of strings. |
| `tags(uri)` | The file's tags, as a list of strings. Without it, a `tags` list in the file's dictionary is used. Shown in the status bar and the browse tooltip. |
| `available_tags(uri)` | Every tag the file could be given, as a list of strings, for the tag editor. Without it, only the file's own tags are offered. |
| `set_tags(uri, tags)` | Gives the file exactly `tags`. With it, the editor is offered, and the `edit_tags` capability is reported. |
| `performers(uri)` | The file's performers, as a list of strings. Without it, a `performers` list in the file's dictionary is used. |
| `available_performers(uri)` | Every performer the file could be given, as a list of strings, for the performer editor. |
| `set_performers(uri, performers)` | Gives the file exactly `performers`. With it, the editor is offered, and the `edit_performers` capability is reported. |
| `editable_properties(uri)` | The properties of the file that can be changed, as dictionaries with `key`, `label`, `value` and `kind` (`text`, `multiline` or `bool`; a bool's value is `true` or `false`, given as one or as text), for the property editor. |
| `set_properties(uri, properties)` | Gives the file the properties named in the dictionary of keys to new values, as text. With it, the editor is offered, and the `edit_properties` capability is reported. |
| `remote_cover(uri)` | A still picture another system holds for the file, as encoded image bytes, or `None`: shown as a video's thumbnail where no frame was chosen for it locally. |
| `set_remote_cover(uri, data)` | Replaces that picture with the encoded image bytes `data`: a frame chosen locally for a video's thumbnail is sent this way. With `remote_cover`, the `remote_cover` capability is reported. |
| `enrich(uri)` | What another system knows of a file at any location — a dictionary with `title`, `tags`, `performers`, `rating` (1 to 100), `views` and `watched_seconds` — or `None`. Asked for the item in front of the user, wherever it is: a filesystem marks itself able to enrich by having this method, and is then also asked for available tags and tag changes of files it matched elsewhere. What it answers is kept locally for a week and shown from there until it goes stale, except where one file is asked for on its own. |
| `enrich_many(uris)` | What it knows of each of a list of addresses, as a dictionary by address to the same dictionaries as `enrich`, asked for together — used for the titles shown across a folder, so a filesystem with a server asks once for many files. Without it, each file is asked for on its own. |
| `local_path(uri)` | A path at which other programs can read the file, or `None`. |
| `delete(uri)` | Deletes the file. Without it, the app does not offer to. |
| `set_mode(uri, mode)` | Sets the permission bits. Without it, permissions cannot be changed. |
| `free_space(uri)` | The bytes free, or `None`. |
| `watch(uri)`, `unwatch(uri)` | Starts and stops reporting changes to a folder with `rsimgv.vfs.notify`. |

A file's dictionary has `name` (without any `/`), and optionally `is_dir`, `size`, `modified`, `accessed` and
`created` (seconds since the epoch), `content_type` (guessed from the name otherwise), `display_name`, `hidden`,
`is_symlink`, `symlink_target`, `mode`, `owner`, `group`, `tags` and `performers` (lists of strings another
system knows the file by, shown in the status bar and the browse tooltip), `title` (the title another system
knows the file by, shown in its place where remote titles are shown) and `rating` (1 to 100).

Raise `FileNotFoundError` for a file that is not there and `PermissionError` for one that may not be read. Any other
exception is printed and shown as the reason the operation failed.

A location is `scheme://authority/path`. Inside a container it is `scheme:<container's location>!/<path inside>`, for
example `zip:file:///home/me/a.cbz!/ch1/p01.jpg`, and containers nest. Names are percent-encoded.
`rsimgv.vfs.split(uri)` gives the container's location and the decoded path inside it.

**Threads.** `list`, `stat`, `open` and the methods of the files `open` returns are called on worker threads, so they
may block, and must not touch GTK or call `rsimgv.host.call`. rsimgv calls one filesystem from one thread at a time.
`watch` and `unwatch` are called on the main thread, and wait for any call in progress: keep a filesystem that
watches quick.

A file with no local path is copied to `~/.cache/rsimgv/vfs` for the programs that need one: video playback,
`ffmpeg`, `ffprobe` and scripts. The cache is kept to 2 GiB.

The bundled `au.topher.zip-archives` plugin is a complete, read-only example.

## `rsimgv` module

```python
rsimgv.host.call(method, params=None) -> dict
rsimgv.host.log(level, message)
rsimgv.host.config_path() -> str
rsimgv.host.plugin_id
rsimgv.host.generation

rsimgv.ui.connect(widget, signal, callback) -> int
rsimgv.ui.idle_add(callback) -> int
rsimgv.ui.timeout_add(ms, callback) -> int
rsimgv.ui.source_remove(id)
rsimgv.ui.disconnect_all()

rsimgv.notify(text, level="info", seconds=4)
rsimgv.request_reload()
rsimgv.__version__            # the version of rsimgv, such as "26.12.0"
rsimgv.action_done(result, token=None)

rsimgv.vfs.open(uri) -> file          # any location, read-only: read, seek, tell, close
rsimgv.vfs.stat(uri) -> dict          # name, is_dir, size, modified
rsimgv.vfs.split(uri) -> (container_uri, inner_path)
rsimgv.vfs.notify(uri, kind, to=None) # kind: added, changed, removed, moved, unmounted
```

- `host.call` runs the same methods as the JSON IPC, on the GTK main thread.
- `ui.idle_add` is safe to call from a worker thread and runs the callback on the GTK main thread.
- `ui.connect` and `ui.timeout_add` are tracked and cleaned up on reload.
- The plugin context is available in every callback the host runs for the plugin — `ui.connect` and
  `ui.timeout_add` callbacks, signal handlers, `idle_add` callbacks queued from the main thread, panel
  destruction and deactivation — so `host.config_path()`, `host.plugin_id`, `host.generation`,
  `ui.disconnect_all()` and friends work there. Reloading runs the old generation's callbacks out; an
  `idle_add` callback queued by a previous generation is dropped rather than run.
- `action_done` reports an action's result. An IPC `actions.run` waits for it and returns the result to the
  client (up to 120 seconds); a dictionary with an `error` key becomes an error response. Called without a
  token it resolves the in-flight sync action; a plugin finishing on its own worker thread should pass the
  token it was handed (`rsimgv.host.action_token`, also `context["action_token"]` on a sync invocation) as
  `action_done(result, token=...)` so nested and concurrent sync actions cannot complete each other.
- Reloading one plugin replaces only that plugin's panels and actions; other plugins' panels are untouched.
  Renamed or removed actions stop existing (their bindings report as unknown) and new manifest actions appear.
- A plugin's Python module name is derived from its id with `-` and `.` escaped (`_dash_`, `_dot_`), so
  `a-b` and `a.b` coexist; do not rely on the exact `sys.modules` name.
- `vfs.open` files: `read(n)` never drops bytes the plugin returns past `n` (they are served by the next
  read). Reading a whole file with `read()` is capped at 32 MiB and oversized reads past the cap fail with an
  error instead of allocating. Change notifications are coalesced and delivered in bounded batches, so a
  chatty plugin cannot freeze the window.
- Plugins are trusted code. A C-extension crash can terminate rsimgv.

## IPC

`actions.run` with a plugin action blocks until the plugin calls `rsimgv.action_done` and returns its
result:

```json
{"id": 1, "method": "actions.run", "params": {"name": "plugin.com.example.llm-screenshot.analyze"}}
{"id": 1, "result": {"result": "The picture shows ..."}}
```

`plugins.list` and `plugins.reload` are also available. A plugin action started from a keybinding or menu
does not wait; it reports errors as window notifications.

## Bundled Zip Archives plugin

`au.topher.zip-archives` opens `.zip` and `.cbz` files as folders. See its README.

## Bundled Stash plugin

`au.topher.stash` serves a [Stash](https://github.com/stashapp/stash) server's scenes, images, galleries,
performers, studios and tags under `stash:///`, listed under Locations in the sidebar. Set the server address and API
key in its settings. What rsimgv holds of a file — its rating, views, time watched and favourite — is the truth and is
sent to the matching scene, replacing what the server holds, a favourite as a `Favourite` tag; the **Export all data to
Stash** button in its settings sends everything at once. A scene's or image's tags and performers are shown in the
status bar and the browse tooltip, and the **Edit Tags** and **Edit Performers** actions change them on the server;
for a file on this computer that the server also has, they are looked up by oshash the same way. A scene's or image's
title is likewise shown for such a file in place of its file name, in the browse view, the playlist and the thumbnail
bar, where remote titles are shown: the **Toggle Remote Titles** action and the *Show remote titles* setting turn that
off. Titles and the rest of what the server says are asked for in batches and kept locally for a week, so a folder
already asked about shows them at once. The **Edit Properties** action changes a scene's or image's title, code,
details, director or photographer, date, URLs and organized flag on the server. A scene's cover image is shown as its
thumbnail where no frame was chosen for it locally, and a frame chosen locally is sent to the server as its cover.
A file that is also on this computer, at the server's path and with the same oshash, is read from disk.
Other videos play from the server directly, with the key in the address given to the player and
`ffmpeg`. See the plugin's README for the layout and limits.

## Bundled LLM Screenshot plugin

Configuration is on the Plugins page or in
`$XDG_CONFIG_HOME/rsimgv/plugins/com.example.llm-screenshot/config.json`:

```json
{
  "base_url": "https://api.openai.com/v1",
  "model": "gpt-4o-mini",
  "prompt": "Describe this image and identify anything notable about it.",
  "max_tokens": 500,
  "timeout_seconds": 60,
  "api_key_env": "OPENAI_API_KEY"
}
```

The API key is read from the environment variable named by `api_key_env`; it is never stored in the config
file. Open a picture or video in the viewer and press `Ctrl+Alt+L`, or choose **Analyze with LLM** from the
main menu. The description appears in a persistent overlay notification and the sidebar panel.

## Bundled AI Upscale plugin

`au.topher.upscale` runs an ncnn/Vulkan upscaler (`upscayl-bin` or `realesrgan-ncnn-vulkan`) on the viewed or
selected picture and keeps the result in rsimgv's data folder, where the viewer shows it in place of the
original. Press `Ctrl+Alt+U` or choose **Upscale picture** from the main menu, and `U` in the viewer to switch
between the original and the upscaled copy, or `Shift+U` to compare them either side of a draggable divider. See the plugin's README for requirements and settings.

## Bundled LLM Chat plugin

`au.topher.llm-chat` adds a persistent chat to the sidebar, and over the picture in the viewer (`Ctrl+Alt+C` shows or hides it). Each message is sent to an OpenAI-compatible
vision model with the viewer's current picture or frame, its filename and its metadata. Replies are shown as markdown with the model's reasoning, and can be read aloud. The model can use tools to keep
memories and to control the viewer (zoom, next and previous, play and pause). Voice input and
spoken replies can use an HTTP endpoint or a local program such as `whisper-cli` or `piper`, and a hands-free
voice conversation listens for speech, sends it and speaks the reply (`Ctrl+Alt+V`). See the
plugin's README for settings.

## MCP server (built in, not a plugin)

rsimgv serves the Model Context Protocol itself on `http://127.0.0.1:8765/mcp`, so MCP clients such
as Claude Code can drive the viewer, browse folders and change settings. It is enabled and configured
under Preferences → Integration → Remote control → MCP server (the listen address — use `0.0.0.0` for
remote clients such as Open WebUI, with a token — bearer token, port and read-only mode included).
See [MCP.md](MCP.md) for the endpoint, settings and tool catalogue.

## Limits

- Hot reload re-imports Python modules; C extensions and GObject types from earlier generations stay
  loaded for the process lifetime.
- A plugin stuck in a loop blocks the GTK thread.
- Native Rust plugins are not implemented yet.
