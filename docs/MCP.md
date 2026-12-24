# MCP server

rsimgv serves the [Model Context Protocol](https://modelcontextprotocol.io) itself (it is built in, not a
plugin) so an MCP client can browse folders, drive the viewer, read what it shows and change settings.

The endpoint is `http://127.0.0.1:8765/mcp` (streamable HTTP, JSON responses), served by
`src/services/mcp.rs` whenever it is enabled. By default it listens on the loopback interface only and
rejects requests whose `Host` or `Origin` is not local. The tools can change settings and run any action,
so set a token if other local users share the machine.

## Enabling and settings

Enable it and set its options under **Preferences → Integration → MCP server**. Changes
apply at once. The same settings live under `remote.mcp.*` in `rsimgv.conf`:

| Setting | Default | Meaning |
| --- | --- | --- |
| `enabled` | off | Serve MCP at all. |
| `port` | 8765 | Listening port. |
| `bind-address` | 127.0.0.1 | Address to listen on. `0.0.0.0` accepts connections from the network. |
| `token` | empty | When set, clients must send it as a Bearer token. Required when `bind-address` is not loopback; the server refuses to start without one. |
| `read-only` | off | Hides every tool that is not marked read-only: navigation, actions, settings changes. |
| `allow-raw-methods` | off | Adds `call_method`, which reaches any host method and bypasses the limits below. |

The server speaks plain HTTP. Do not expose it beyond a trusted network without a TLS reverse proxy.

## Connect Claude Code

```sh
claude mcp add --transport http rsimgv http://127.0.0.1:8765/mcp
```

With a token: add `--header "Authorization: Bearer <token>"`.

## Open WebUI

1. Set the listen address to an address Open WebUI can reach (`0.0.0.0` for all), set a token, and enable
   the server.
2. In Open WebUI, open **Admin Settings → External Tools → Add**, choose type **MCP (Streamable HTTP)**, and
   enter the URL, with auth **Bearer** and the token.
   - Open WebUI in Docker on the same machine: `http://host.docker.internal:8765/mcp` (on Linux add
     `--add-host=host.docker.internal:host-gateway`).
   - Another machine: `http://<rsimgv-host>:8765/mcp`.
3. Allow the port through the firewall if needed.

Open WebUI calls the server from its backend, so the model needs no access to your browser.

## Upgrading from the Python plugin

The bundled Python plugin `au.topher.mcp-server` was replaced by this built-in server and removed from
the bundled plugins. Its settings do not migrate: set the port, token and modes above instead. If you
have your own copy of the plugin installed and enabled, disable or remove it — the two would fight over
the same port, and the second to start would fail to listen.

## Tools

62 tools by default (63 with `call_method`), each with MCP annotations (`readOnlyHint`,
`destructiveHint`, ...); the catalogue below lists them with their arguments, and what is deliberately
left out. Two positioning tools are worth knowing apart: `seek` goes to an **absolute** position in seconds from the start of the video (94 is 1:34), while `seek_relative` moves by seconds from wherever playback is now; `video_playback`'s `seek` and `seek_relative` commands do the same.

- **Look:** `get_status` (start here), `get_media_info`, `get_screenshot` (the viewer as shown, jpeg by default), `get_screenshot_full` (the whole frame with none of the viewer's filters applied), `get_screenshot_cropped` (the whole frame cropped by `[top, right, bottom, left]` pixels from each side) and `get_screenshots_at` (frames at given timestamps, without seeking the video shown), the screenshots' answers also holding media metadata (directory, filename, width, height, position and duration by default; `metadata` chooses others), and `get_thumbnails` (images; `format`
  png or jpeg, `quality`, `max_size`), `get_file_info`, `get_file_state`, `list_favourites`, `get_favourites`, `get_playlist`, `get_marked_files`, `get_history` and `list_history` (what rsimgv keeps of how files were watched: rating, views, watched time, plays, and a video's heat). `get_media_info` reports
  state too: playing, volume, mute, repeat, slideshow, rotation, zoom, fit and whether the item is a favourite.
- **Browse:** `list_files` (paged, filterable), `search_files` (the search bar's query language), `open_folder`, `navigate`, `step_folder`, `select_file`,
  `open_item`, `close_viewer`, tabs, bookmarks and favourites (`set_favourite`). The browse view's marks are
  `select_all`, `select_none` and `select_range` (by position, replacing or adding), read with `get_marked_files`.
- **Viewer:** `viewer_navigate`, `image_view`, `transform_view`, `video_playback` (play, pause, seek, chapters, speed), `seek` (absolute position from the start), `seek_relative` (move from the current position), `video_view` (aspect, crop, timed settings), `set_crop_bounds` (a video's exact crop, in whole-frame pixels), `slideshow` (start, stop, toggle), `rate_item` (1 to 5 stars for a file by path, or for the viewed item; 0 or unset clears it),
  `playlist_control`, `playlist_toggle_item`, and the playlist by paths and position: `add_to_playlist`, `remove_from_playlist`, `remove_from_playlist_by_position`, `clear_playlist`, `save_playlist`, `load_playlist`.
  `toggle_sidebar` shows, hides or toggles the sidebar, the viewer's thumbnail bar, the playlist panel and the sidebar's folder tree.
- **Messages:** `show_message` (optionally persistent, with a close button or not), `update_message` and
  `dismiss_message`.
- **Everything else:** `list_actions` finds an action by text and `run_action` runs it, by default in the
  context it acts in. Actions that open
  dialogs, quit, need a pointer or depend on keyboard focus are refused, and plugin and remote control
  settings (`plugins.*`, `remote.*`) cannot be read or changed.

rsimgv must be running with a window open; calls made without one return an error.

## Tool catalogue

What the built-in MCP server exposes and what it leaves out, and why.

## Implementation status

Everything below is implemented in `src/services/mcp.rs` (62 tools by default, 63 with `call_method`,
23 of them read-only), on top of the host methods in `src/services/remote.rs`. Changes from the
Python plugin it replaced: `seek` (absolute position, over the `view.seek_to` host method) sits beside `seek_relative` (a move from the current position), and `video_playback`'s `seek`/`seek_relative` commands mirror them, descriptions saying so; `get_screenshot`, `get_screenshot_full` and `get_screenshot_cropped` capture the viewer as shown, whole, and whole cropped by pixels from each side respectively (jpeg by default; their answers hold media metadata, by default directory, filename, width, height, position and duration), over the `view.screenshot`, `view.screenshot_full` and `view.screenshot_cropped` host methods, and `set_crop_bounds` sets a video's exact crop over `view.set_crop_bounds`; `get_screenshots_at` captures frames at timestamps over `view.screenshots_at` without seeking the video shown; the old `view_screenshot` tool is gone (the host method's fraction crop remains for raw callers) and `view_info` is `get_media_info` now; `image_view`'s `steps`
repeats only the zoom and pan commands it always described; and the settings tools hide `remote.*`
as well as `plugins.*`, because the server's own settings (token included) live there now. Differences from the first draft of this list:

- `slideshow` has `start` and `stop` as well as `toggle`, because `view.info` now reports whether a slideshow
  is running (`slideshow`), so the plugin can read it and toggle only when the state does not already match.
  Its shuffle order still has no readback, so `toggle_shuffle` only toggles.
- `video_playback` likewise has `play` and `pause` beside `play_pause`, reading `playing` from `view.info`.
- The `playlist.load`, `playlist.save` and `playlist.clear` actions still open dialogs (or ask), so they stay
  excluded as actions; the `load_playlist`, `save_playlist` and `clear_playlist` tools do the same work by
  path through `playlist.load`, `playlist.save` and `playlist.clear`, added for the purpose.
- Browse marks have typed tools now: `select_all`, `select_none` and `select_range` set them through
  `files.set_marked`, added for the purpose, even though the `cursor.*` actions stay excluded.
- `rate_item` takes an optional `path` (rated through `history.set`, by file) and an optional `stars`
  (0, null or unset clears); with no path it rates the item in the viewer, as it did at first.
- `video_view` takes the ratio as `aspect` (`auto`, `4:3`, `16:9`, `9:16`, `1:1`, `3:2`, `2:3`, `21:9`).
- `file_metadata` is `get_file_info`, and returns `{files: [...]}`.
- `win.toggle-fullscreen` is allowed through `run_action`.
- `viewer_navigate` and the other action wrappers return `{ran: <action>}`, not the new state, because the
  window may not have updated when the action returns. Call `get_status` to see the result.
- `call_method` exists but is hidden unless the Allow raw host methods setting is on.
- Tool annotations (`readOnlyHint` and so on) are sent, and `read_only` mode hides every tool without
  `readOnlyHint`.

Source material: the host methods in `src/services/remote.rs`, the 101 keybound actions in
`src/keybindings/actions.rs`, and the plugin actions (`au.topher.upscale`, `au.topher.llm-chat`).

## Principles

1. **Few, well-typed tools for what models do often; one discoverable `run_action` for the long tail.**
   Never one tool per action: most actions are keyboard-level UI moves that take no arguments.
2. **Group small variants behind an enum argument** (`direction: back|forward|up`) instead of separate
   tools. Fewer tools means less context and better tool choice for small local models.
3. **Return structured JSON**: `structuredContent` plus the same JSON as text for clients that ignore it.
   Images (screenshots, thumbnails) are image content blocks, never base64 inside text.
4. **Annotate every tool**: `title`, `readOnlyHint`, `destructiveHint`, `idempotentHint`,
   `openWorldHint: false`. `read_only` mode is then "hide every tool without `readOnlyHint`", not a name list.
5. **Absolute paths in, absolute paths out.** File names are accepted only where the host already accepts them.
6. **Bound the output.** Anything that lists files takes `limit` and `offset` and reports `total`.
7. **Errors** are tool results with `isError: true` and the host's message, not JSON-RPC errors.
8. **The MCP client must not be able to change the MCP server's own exposure** (see "Excluded").

## The original 27 tools, and what became of each

This was the review that produced the current catalogue; the verdicts below are its outcome, kept for the
reasons behind each merge or rename. Two later additions are not in it: `actions.run` takes a `context`
naming the context an action acts in (so `list_actions` reports each action's `contexts` and `run_action`
accepts one), and `view.info`'s `favourite` field joins the state it already reported.

| Current tool | Host method | Verdict |
| --- | --- | --- |
| `get_media_info` | `view.info` | **Keep** (as `get_media_info`). Extend host to report paused, volume, mute, zoom, rotation (see gaps). |
| `view_screenshot` | `view.screenshot` | **Removed.** `get_screenshot` (jpeg by default, with `get_screenshot_full` and `get_screenshot_cropped` beside it) replaced it; the host method's fraction crop remains for raw callers. |
| `window_info` | `window.info` | **Merge** into `get_status`. |
| `selected_file` | `files.selected` | **Merge** into `get_status`. |
| `list_tabs` | `tabs.list` | **Keep.** |
| `open_tab` | `tabs.open` | **Keep.** |
| `activate_tab` | `tabs.activate` | **Keep.** |
| `close_tab` | `tabs.close` | **Keep**; mark destructive. |
| `list_files` | `files.list` | **Change**: add `limit`, `offset`, `query`, `media_only`; return a list, not a name-keyed map. |
| `select_file` | `files.select` | **Merge** with `select_file_index` into one `select_file` taking `file` or `index`. |
| `select_file_index` | `files.select_index` | **Merge** (above). |
| `navigate_to` | `navigate.to` | **Keep**, rename `open_folder`. |
| `navigate_back/forward/up` | `navigate.*` | **Merge** into `navigate {direction, n}`. |
| `next_folder`, `previous_folder`, `next_media_folder`, `previous_media_folder` | `navigate.*` | **Merge** into `step_folder {direction, media_only}`. |
| `file_metadata` | `metadata.get` | **Keep**, cap `paths` at 50. |
| `list_bookmarks` | `bookmarks.list` | **Keep.** |
| `list_actions` | `actions.list` | **Change**: `query`, `scope` filters; drop `icon`/`defaults`; hide excluded actions; keep `contexts`. |
| `run_action` | `actions.run` | **Keep**, with the exclusion list below, `value`/`target` typed as number/string, and an optional `context`. |
| `show_message` | `messages.show` | **Keep**, low priority. Lets the model tell the user something on screen. |
| `describe_settings` | `settings.describe` | **Change**: `query` filter; hide excluded keys. |
| `get_setting` | `settings.get` | **Keep.** |
| `set_setting` | `settings.set` | **Keep**, with the excluded-key list. |
| `call_method` | any | **Remove from the default set.** Offer behind an `allow_raw_methods` setting (off by default); it bypasses every other safeguard. |

That takes 27 tools to about 22, with fewer distinct decisions for the model.

## Proposed catalogue

R = read-only, W = changes state, D = destructive.

### Observe

| Tool | Args | Returns | Purpose | |
| --- | --- | --- | --- | --- |
| `get_status` | none | `{folder, selected_file, selected_index, viewer_open, tab:{id,index}, sidebar, item?:{filename, mime_type, width, height, position, duration, fps, speed}}` | One call that orients the model. Replaces `window_info`, `selected_file`, most `get_media_info` use. Built from `window.info`, `files.selected`, `tabs.current`, `view.info`. | R |
| `get_media_info` | none | the `view.info` object | Detail on the viewed item. Kept for when `get_status` is more than needed. | R |
| `get_screenshot` | `format?: png\|jpeg` (default jpeg), `quality?: 1-100` (default 85), `max_size?: int` (longest side, never enlarges), `metadata?: string[]` (get_media_info fields; default directory, filename, width, height, position, duration; empty for none) | image block + `{format,width,height,source_width,source_height,metadata}` text | The picture or video frame as the viewer shows it, with its crop, scale, pan and other filters applied. **Implemented.** | R |
| `get_screenshot_full` | `format?: png\|jpeg` (default jpeg), `quality?: 1-100` (default 85), `max_size?: int` (longest side, never enlarges), `metadata?: string[]` (as `get_screenshot`) | image block + `{format,width,height,source_width,source_height,metadata}` text | The picture or video frame whole, with none of the viewer's filters applied: for a video, the frame as decoded and turned upright, so `source_width`/`source_height` are the size crop bounds (pixels cropped from each side) apply to. **Implemented.** | R |
| `get_screenshot_cropped` | `bounds: [top, right, bottom, left]` (pixels cropped from each side of the whole picture), `format?: png\|jpeg` (default jpeg), `quality?: 1-100` (default 85), `max_size?: int` (longest side, never enlarges; applied after the crop), `metadata?: string[]` (as `get_screenshot`) | image block + `{format,width,height,source_width,source_height,bounds,metadata}` text | The whole frame (as `get_screenshot_full` captures it) cropped to `bounds`: the part kept is the width less left and right, by the height less top and bottom. **Implemented.** | R |
| `get_screenshots_at` | `timestamps: number[]` (seconds from the start, max 12), `format?: png\|jpeg` (default jpeg), `quality?: 1-100` (default 85), `max_size?: int` (default 1280, longest side, never enlarges), `metadata?: string[]` (as `get_screenshot`) | text `{screenshots:[{timestamp,actual_timestamp,format,width,height,source_width,source_height} or {timestamp,error}],metadata}` followed by one image block per captured frame, in that order | Frames at the given timestamps from the video shown, without seeking it: each is the whole frame as decoded and turned upright, with none of the viewer's filters applied, and its image block carries its timestamp and actual timestamp. A timestamp past the end captures the last frame. **Implemented.** | R |
| `get_thumbnails` | `paths: string[]` (max 12), `max_size?: int` (default 256, max 2048), `format?`, `quality?` | text `{images:[{path,size,width,height,format}], missing:[path]}` followed by one image block per found file, in that order | Let a model look at a folder without opening each file. Size is the largest cached thumbnail not above `max_size`. **Implemented.** | R |
| `get_file_info` (was `file_metadata`) | `paths: string[]` (max 50) | `{files:[{path,name,is_dir,size,modified,mime_type,media,media_pending,favourite}]}` | Size, type, dimensions, codec. `media_pending` means "ask again shortly". | R |
| `get_file_state` | `path` | `{path, hash, values}` | Saved per-file state such as the resume position. | R |
| `get_history` | `path` | the `history.get` object | Rating (1 to 100), views, watched time, plays and a video's heat for one file. | R |
| `list_history` | `query?`, `limit?`, `offset?` | `{total, history:[{path,rating,views,watched_seconds,plays}]}` | Every watched file's history, newest first. | R |

### Browse and select

| Tool | Args | Returns | Purpose | |
| --- | --- | --- | --- | --- |
| `list_files` | `path?`, `query?`, `media_only?`, `limit?` (default 100), `offset?` | `{path, total, files:[{name,path,is_dir,size,modified}]}` | List the current tab's items (in tab order) or a folder from disk. | R |
| `search_files` | `query`, `path?`, `recursive?`, `limit?` | same shape as `list_files` | Find by name or attribute. Needs a host method over `src/search` (see gaps). | R |
| `open_folder` | `path` | `{current_path}` | Browse a folder in the current tab. | W |
| `navigate` | `direction: back\|forward\|up`, `n?` | `{moved, current_path}` | History and parent navigation. | W |
| `step_folder` | `direction: next\|previous`, `media_only?` | `{path}` (null at the end) | Walk the folder tree. | W |
| `select_file` | `file?` (name or path) or `index?` (negative from end) | `{selected, index}` | Move the cursor; opens nothing. | W |
| `select_all` | none | `{selected, total}` | Mark every item in the current browse view. | W |
| `select_none` | none | `{selected, total}` | Unmark every item in the current browse view. | W |
| `select_range` | `start`, `end` (negative from end), `add?` | `{range, selected, total}` | Mark a range of items by position, replacing the marks or adding to them. | W |
| `toggle_sidebar` | `panel?` (`sidebar\|thumbnails\|playlist\|folder_tree`), `shown?`, or `sidebar?`/`thumbnails?`/`playlist?`/`folder_tree?` booleans | `{sidebar, thumbnails, playlist, folder_tree}` | Show, hide or toggle the sidebar and its companion panels. With nothing, toggles the main sidebar. | W |
| `open_item` | none | `{filename}` | Show the selected picture or video in the viewer. Wrap `win.toggle-viewer`. | W |
| `close_viewer` | none | `{}` | Return to the browse view. Wrap `view.close`. | W |

### Favourites

| Tool | Args | Returns | Purpose | |
| --- | --- | --- | --- | --- |
| `list_favourites` | none | `{total, paths}` | Every favourite, in the order they were made. The `favourites:///` folder lists them too. | R |
| `get_favourites` | `paths: string[]` (max 50) | `{favourites:[{path,favourite}]}` | Whether each given file is a favourite; lighter than `get_file_info`. | R |
| `set_favourite` | `paths: string[]` (max 50), `favourite?: bool` | `{favourites:[{path,favourite}]}` | Make files favourites, or take them back; with no `favourite` each is toggled. | W |

### Tabs and bookmarks

| Tool | Args | Returns | Purpose | |
| --- | --- | --- | --- | --- |
| `list_tabs` | none | `{tabs:[{id,index,path,active}]}` | | R |
| `open_tab` | `path`, `activate?` | `{id,index}` | | W |
| `activate_tab` | `index` or `id` | `{}` | | W |
| `close_tab` | `index` | `{}` | | D |
| `list_bookmarks` | none | `{bookmarks:[{name,path}]}` | | R |
| `add_bookmark` | `path`, `name?` | `{}` | Host method exists, not yet exposed. | W |
| `remove_bookmark` | `path` | `{}` | Host method exists, not yet exposed. | D |

### Viewer and playback (typed wrappers over actions)

Enum-grouped so the model does not need `list_actions` for the common things. Each maps to existing actions
and validates `value` against the action's range before calling `actions.run`.

| Tool | Args | Returns | Purpose | |
| --- | --- | --- | --- | --- |
| `viewer_navigate` | `to: previous\|next\|first\|last` | `{filename}` | Step through the folder (or playlist) in the viewer. `view.step` with the target. | W |
| `image_view` | `command: zoom_in\|zoom_out\|zoom_reset\|fit_window\|fit_width\|fit_height\|fill\|original\|pan_up\|pan_down\|pan_left\|pan_right\|cycle_fit\|toggle_upscaled\|compare_upscaled`, `steps?: int` | `{ran, steps}` | Zoom, fit and pan a picture, in the image context. | W |
| `transform_view` | `command: rotate_cw\|rotate_ccw\|set_rotation\|flip_h\|flip_v`, `degrees?: 0\|90\|180\|270` | `{}` | Rotation and mirroring for pictures and videos. | W |
| `video_playback` | `command: play\|pause\|play_pause\|seek\|seek_relative\|frame_step\|chapter\|set_speed\|adjust_speed\|repeat\|mute\|volume`, `value?: number`, `target?: video\|application`, `direction?: next\|previous` | `{ran}`, `{playing, changed}` or `{position}` | `seek` is **absolute**: value is the position in seconds from the start (94 is 1:34, 0 is the start), returning `{position}`; `seek_relative` moves by value seconds from the current position (negative back, clamped to the video). `frame_step` is likewise relative, in frames. A multiple for `set_speed`, a percent change for `adjust_speed` and `volume`. `play`/`pause` read `playing` first; `chapter` needs `direction`. | W |
| `seek` | `seconds` | `{position}` | Go to an **absolute** position in the video, in seconds from its start: 94 is 1:34, 150 is 2:30, 0 is the start, wherever playback is now (clamped to the end). Position is where playback lands. | W |
| `seek_relative` | `seconds` | `{ran}` | Move **relative** to the current position by that many seconds (30 forwards, -10 back; clamped to the video): from 1:04, 30 lands at 1:34. For a position from the start, use `seek`. | W |
| `set_crop_bounds` | `top`, `right`, `bottom`, `left` (ints, pixels cropped from each side of the whole frame; `bounds: [top, right, bottom, left]` also accepted) | `{bounds:{top,right,bottom,left}, source_width, source_height}` (the bounds kept) | Set a video's exact crop, held and kept with the file: the part kept is the width less left and right, by the height less top and bottom. The kept rectangle's edges are rounded to even pixels. Fails for a picture. **Implemented.** | W |
| `video_view` | `command: zoom_in\|zoom_out\|zoom_reset\|pan_*\|set_aspect\|cycle_aspect\|toggle_crop\|cycle_crop\|lock_crop\|toggle_backdrop\|toggle_svp\|timeline_set\|timeline_remove\|timeline_clear\|timeline_step\|set_thumbnail_frame`, `aspect?: auto\|4:3\|16:9\|...`, `direction?: forward\|backward\|reset\|next\|previous` | `{ran}` | Framing of a video, in the video context; `cycle_crop` steps the crop shape, `timeline_*` manage settings that apply from a position on. | W |
| `slideshow` | `command: start\|stop\|toggle\|toggle_shuffle` | `{ran}` or `{slideshow, changed}` | `start`/`stop` read `view.info`'s slideshow state first; the shuffle order has no readback. | W |
| `rate_item` | `path?`, `stars?: 0-5` (unset clears) | `{path?, stars, rating, history?}` or `{ran, filename, stars, rating}` | Rate a file by path, or the viewed item with no path, 1 to 5 stars; 0 or unset clears. | W |

### Playlist

| Tool | Args | Returns | Purpose | |
| --- | --- | --- | --- | --- |
| `playlist_control` | `command: play\|next\|previous\|first\|last\|shuffle` | `{ran}` | `playlist.play`, `playlist.step` and `playlist.shuffle`. | W |
| `playlist_toggle_item` | none | `{}` | Add or remove the viewed item (or the marked ones). Wrap `playlist.toggle`. | W |
| `add_to_playlist` | `paths: string[]` (max 200) | `{added, total}` | Add files to the playlist's end; folders add their media. | W |
| `remove_from_playlist` | `paths: string[]` (max 200) | `{removed, total}` | Remove files (or everything under a folder) from the playlist. | W |
| `remove_from_playlist_by_position` | `position` (negative from end) | `{position, removed, path, total}` | Remove the item at a shown position. | W |
| `clear_playlist` | none | `{removed, total}` | Take every item off the playlist. | D |
| `save_playlist` | `path` | `{path, total}` | Save the playlist to a file; the format follows its extension. | W |
| `load_playlist` | `path`, `mode?: add\|replace` | `{loaded, skipped, total, path}` | Load a playlist file, appended or replacing. | W |
| `get_playlist` | none | `{items:[{path}], current, shuffled}` | **Needs a host method.** | R |

### Settings and messages

| Tool | Args | Returns | Purpose | |
| --- | --- | --- | --- | --- |
| `describe_settings` | `query?`, `limit?` | `{settings:[{key,type,description,default,value}]}` | | R |
| `get_setting` | `key` | `{key,value}` | | R |
| `set_setting` | `key`, `value` (null resets) | `{key,value}` | Refuses the excluded keys. | W |
| `show_message` | `text`, `level?`, `seconds?`, `position?`, `persistent?`, `dismissible?` | `{id}` | Put a note on screen for the user. Persistent stays until dismissed. | W |
| `update_message` | `id`, `text` | `{}` | Change a shown message's text. | W |
| `dismiss_message` | `id?` | `{}` | Take down one message, or every message with no `id`. | W |

### Discovery and escape hatch

| Tool | Args | Returns | Purpose | |
| --- | --- | --- | --- | --- |
| `list_actions` | `query?`, `scope?: global\|browse\|view\|image\|image-editor\|video\|playlist\|tree`, `limit?` | `{actions:[{name,label,description,scope,contexts,value?,target?}]}` | Find an action. Includes plugin actions. | R |
| `run_action` | `name`, `value?: number`, `target?: string`, `context?: string` | `{}` or the plugin's result | Run any non-excluded action, optionally in a named context. Plugin actions can take up to 120 s (upscale). | W |
| `list_plugins` | none | the `plugins.list` result | See what is loaded. | R |

## Excluded (not exposed over MCP)

### Host methods

| Method | Why |
| --- | --- |
| `settings.list`, `settings.update`, `settings.reset` | `describe_settings` and `set_setting` cover them; bulk writes are hard to review. |
| `plugins.settings`, `plugins.set-setting`, `plugins.reload` | A client could rewrite this plugin's own `bind_address`, `token` or `read_only`, or load other code. |
| `files.set_state`, `files.reset_state` | Niche, and they silently lose a user's resume positions. |
| `history.set` | Writing views, plays and watched seconds would falsify the history; a rating on the item in view goes through `rate_item` instead. |
| `tabs.files`, `tabs.select`, `tabs.current` | `list_files`, `select_file` and `get_status` cover the selected tab; revisit if multi-tab work matters. |
| `window.set_show_sidebar` | UI chrome. |
| `upscaled.path`, `view.reload`, `view.refresh_metadata` | Internal/plugin plumbing. |
| `call_method` (tool) | Opt-in only, see above. |

### Settings keys

`plugins.*` (disabled list, extra directories, auto-reload): these decide what code runs in the app.

`remote.*` (the remote control transports and this server's own settings, token included): changeable
in Preferences only; the host already refuses IPC writes to them, and the server hides them from its
own settings tools so a client cannot read the token or reconfigure its own exposure.

### Actions (hidden from `list_actions`, refused by `run_action`)

| Group | Actions | Why |
| --- | --- | --- |
| Lifecycle | `app.quit` | A remote client should not close the app. |
| Dialogs and modal editors that wait for a person | `win.settings`, `win.settings-option`, `nav.open-folder`, `nav.edit-location`, `nav.bookmark`, `playlist.load`, `playlist.save`, `playlist.clear`, `browse.properties`, `win.toggle-keybinds`, `item.edit-tags`, `item.edit-performers`, `item.edit-properties`, `cache.clear-*` | They block on a human at the desktop (the cache clears ask first, then delete). Use `open_folder`, `add_bookmark` and so on. `load_playlist`, `save_playlist` and `clear_playlist` do the playlist three by path, without the dialogs. |
| Needs its binding | `script` | Each binding names the script to run; a remote call has no binding to take it from, and the host does not run it remotely. |
| Pointer-only | `zoom.in` and `zoom.out` with the `pointer` target, `browse.show-tooltip`, `video.edit-crop` | No pointer exists over MCP. |
| Keyboard cursor and focus | `cursor.*`, `search.*`, `tree.*`, `playlist.move`, `playlist.remove-selected`, `win.focus` | Fragile UI-state moves that depend on focus. `select_file`, `open_folder` and the `select_all`/`select_none`/`select_range` tools (through `files.set_marked`) are the reliable route. Revisit playlist reordering if a use appears. |
| Layout chrome | `win.toggle-sidebar`, `win.toggle-filesystem`, `win.toggle-bookmarks`, `win.toggle-playlist`, `win.playlist-detach`, `view.toggle-thumbnail-bar*`, `view.pin`, `view.toggle-status-bar` | Low value as bare toggles; `toggle_sidebar` covers the sidebar, thumbnail bar, playlist panel and folder tree with readback. `win.toggle-fullscreen` is allowed. |
| Duplicate | `win.notify` | `show_message` replaces it. |

The names rsimgv used for these before its actions were regrouped (such as `win.settings-keybindings` or
`browse.cursor-up`) are excluded too, since rsimgv still runs them.

Everything else (the remaining built-in actions: viewer navigation, zoom/fit/pan, rotate/flip, playback with
chapters and speed adjustment, volume, aspect, crop and timed settings, SVP, backdrop, item rating and
favourites, browse display toggles, playlist navigation, and plugin actions) stays reachable through
`run_action`, in a named context where that matters.

## Host gaps (done)

These were missing from `src/services/remote.rs`; each is now there:

1. **Viewer state readback**: `view.info` also reports `playing`, `volume` (percent), `muted`, `repeat`,
   `slideshow`, `rotation`, `mirrored`, `zoom` (videos), and `fit` and `scale` (pictures); fields that do
   not apply are null.
2. **Playlist state**: `playlist.get`. Changing the playlist still goes through actions
   (`playlist.toggle` and so on); there are no add or remove methods, because the playlist panel
   follows the window's own handlers.
3. **Marked items**: `files.marked`. Marking itself stays unexposed.
4. **Search**: `files.search`, over the search bar's query language. Width, height, fps and duration match
   only for files whose metadata rsimgv has already read; the rest are queued and counted in
   `metadata_pending`. It scans at most 20,000 items, on the window's thread.
5. **Screenshot and thumbnail encoding**: `view.screenshot` and `thumbnails.get` take format, quality and
   size, and `view.screenshot` takes a crop. WebP is deliberately not supported. `view.screenshot_full`
   and `view.screenshot_cropped` (pixel bounds) capture the whole frame with none of the viewer's filters
   applied, and `view.set_crop_bounds` sets a video's exact crop.
6. **Action metadata**: `actions.list` reports each action's `value` (unit, range, default), `target`
   (choices) and `contexts`, and `actions.run` takes a `context`. `list_actions` shows them, `run_action`
   checks against them, and the zoom and pan wrappers name their context (image or video) instead of
   relying on where the desktop focus is.
7. **Marks, playlist mutation, playlist panel**: `files.set_marked`, `playlist.add`, `playlist.remove`,
   `playlist.remove_at`, `playlist.clear`, `playlist.load`, `playlist.save` and `window.set_playlist_shown`
   (with `playlist_shown` in `window.info`) were added so the typed tools above need no dialog and no
   focus-dependent action. Folder paths given to `playlist.add` expand to their pictures and videos, as
   the playlist toggle's targets do.
8. **Absolute position**: `view.seek_to` goes to a position in seconds from the start, so `seek`
   need not compute a relative move from a position that is advancing while the video plays.
9. **Explicit start and stop**: `view.info` reports `playing` and `slideshow`, so `video_playback`'s `play`
   and `pause` and `slideshow`'s `start` and `stop` read the state and toggle only when it does not already
   match, instead of toggling blindly. The slideshow's shuffle order is still not reported.

## Open questions

- Should `viewer_navigate` etc. exist at all, or is `run_action` plus a good `list_actions` enough? The
  wrappers cost about eight tool definitions; the benefit is reliability on small models.
- Is `show_message` worth keeping, or does it only tempt models to narrate to an empty room?
- Should `read_only` gate by annotation (proposed) or keep the explicit name list?
- Do we want per-tool toggles in the MCP server settings, as the Open WebUI tool has valves?
