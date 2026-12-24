# The rsimgv <-> Stash websocket

This document is the contract for the websocket between the rsimgv **Stash plugin**
(`au.topher.stash`, `stash_ws.py` in this directory) and a Stash server that wants to talk to a
running rsimgv. It is written so the Stash side can be implemented from it alone: where a
behaviour is Stash's to choose, this file says what rsimgv expects back.

Protocol version **1**. Everything is JSON text frames over RFC 6455 WebSocket. The `open_media`
command below is **locator-based and runs in both directions**: either side can tell the other to
open a media file identified by its Stash kind/id, by oshash, or by absolute path, optionally at
a given timestamp.

## Roles and shape

- **rsimgv listens; Stash connects.** The plugin is the WebSocket *server*. Stash is the client:
  it dials rsimgv, keeps the connection open, and reconnects when it drops. (This is the reverse
  of the usual Stash-client arrangement, so do not assume Stash is the listening side.)
- The connection is **bidirectional**: Stash sends requests and rsimgv answers them; rsimgv sends
  notifications (what the viewer shows) and commands (things rsimgv wants Stash to do, such as
  opening the media in the viewer) and Stash answers those. `open_media` also runs the other
  way: Stash sends the same command and rsimgv opens (and seeks) in its viewer and answers.
- **Several Stash clients may connect at once.** Notifications are broadcast to all of them.
  rsimgv's commands go to one client: the Stash whose tab is on screen -- the most recently seen
  visible one -- else the most recently connected. A client says it is on screen with `visible`
  in its hello, and sends a `visibility` notification as that changes. A request, and a command
  Stash sends, is answered only to the client that sent it.
- Presence is the connection itself: while the socket is open rsimgv considers Stash connected
  (it logs connect/disconnect), its `hello` message is the announcement, and a dropped socket is
  a disconnected Stash. See [Heartbeats and reconnecting](#heartbeats-and-reconnecting).

```
rsimgv (plugin)                                   Stash
  listen ws://127.0.0.1:9876/ws
        |<----------- websocket connect ----------|
        |------------ hello --------------------->|
        |<----------- hello (client identity) ----|
        |------------ hello_ack ----------------->|
        |<----------- request (rpc/mcp) ----------|
        |------------ response ------------------>|
        |------------ notification (viewer) ------>|
        |------------ command open_media --------->|
        |<----------- response (command) ---------|
        |<----------- command open_media ----------|
        |------------ response (command) --------->|
        |<-> websocket ping/pong, app ping/pong <->|
```

## Endpoint, settings and authentication

The plugin's settings (Preferences -> Plugins -> Stash) name the listener:

| Setting | Default | Meaning |
| --- | --- | --- |
| Listen for Stash on a websocket | on | Serve this protocol at all. |
| Websocket listen address | `127.0.0.1` | Interface to listen on. |
| Websocket port | `9876` | Port to listen on. |
| Websocket token | empty | Shared secret a client must present (below). |
| MCP server address for websocket calls | `http://127.0.0.1:8765/mcp` | Where `kind: "mcp"` calls are handed on (below). |
| MCP token for websocket calls | empty | Bearer token sent to that MCP server. |

Stash connects to `ws://<listen address>:<port>/ws`. `/` is also accepted. A client may offer the
subprotocol `rsimgv-stash-v1`; the server selects it back if offered.

Authentication and admission, checked in the HTTP upgrade:

- **Token.** If a websocket token is set, the client must send it as an
  `Authorization: Bearer <token>` header, an `X-Rsimgv-Token: <token>` header, or a
  `?token=<token>` query parameter. A wrong or missing token gets `401`.
- **Non-loopback listens require a token.** If the listen address is not loopback
  (`localhost`, `127.0.0.0/8`, `::1`) and no token is set, the plugin refuses to listen at all
  and says so in a notification and in rsimgv's log (`--verbose`). This mirrors rsimgv's built-in
  MCP server.
- **Loopback Host/Origin checks.** When listening on loopback, a `Host` that is not this machine
  gets `403`, and so does a browser `Origin` that is not this machine. The Origin check is what
  stops an arbitrary web page in a browser on this machine from opening the socket: browsers
  always send `Origin` on a websocket handshake; a native Stash client sends none, or its own
  loopback one.
- Wrong path: `404`. Not a websocket upgrade, a version other than 13, no key: `400`.

Security notes for the Stash side and its documentation:

- The socket is **plaintext** (`ws://`). With the default loopback listen that is the same trust
  as rsimgv's other local control surfaces, but anyone (or any process) on the machine can
  connect when no token is set and then run any host method below. Set a token if other users
  share the machine, and do not expose the port to a network: for a remote Stash, tunnel it
  (SSH/VPN/a TLS-terminating proxy on loopback) rather than listening on `0.0.0.0` over a
  network you do not trust.

## Framing rules

Standard RFC 6455, with these expectations on Stash:

- **Text frames containing one JSON object per message.** Binary frames are refused
  (close `1003`). Stash's library handles masking and fragmentation either way; the server
  requires masked client frames, reassembles fragmented messages, and caps one incoming message
  at 1 MiB (close `1009` beyond that). Server messages are never fragmented and can be larger
  than that (a screenshot answer, for instance) -- size Stash's read buffer accordingly.
- Every message has a `type` (below). Unknown types from Stash get an error response
  (`invalid_request`); Stash should **ignore** unknown message types from rsimgv, for forward
  compatibility.
- Unknown fields are ignored everywhere; add fields freely, do not remove or retype them.

### Message types

| `type` | Direction | Purpose |
| --- | --- | --- |
| `hello` | both | Announce a side and its protocol version (below). |
| `hello_ack` | rsimgv -> Stash | Answers the client's `hello`. |
| `ping` / `pong` | both | Application-level liveness, with an echoed `id`. |
| `request` | Stash -> rsimgv | An RPC or MCP call Stash wants run. Answered by `response`. |
| `command` | both | Something the sender wants the other side to do (`open_media` and `refresh_media` today). Answered by `response`. |
| `response` | both | Correlates by `id` to a `request` or a `command`. |
| `notification` | both | Fire-and-forget. rsimgv -> Stash carries viewer events; Stash -> rsimgv carries `visibility` (command routing), the rest is logged. |

## The hello exchange

On connect, rsimgv immediately sends:

```json
{
  "type": "hello",
  "protocol": 1,
  "id": "9f2c41ab77d03e51",
  "time": 1735689600.0,
  "server": {
    "name": "rsimgv",
    "plugin": "au.topher.stash",
    "version": "26.12.1",
    "stash_url": "http://localhost:9999",
    "address": "ws://127.0.0.1:9876/ws"
  },
  "capabilities": ["rpc", "mcp", "notifications", "commands", "ping"],
  "current_media": { "...": "see media, below" }
}
```

- `id` is this connection's id (`hello_ack` repeats it).
- `server.stash_url` is the Stash web-interface address the plugin is configured with. Stash can
  compare it with its own address to tell it is talking to the rsimgv instance configured for
  *this* server.
- `current_media` is the media the viewer shows right now, or `null`. After connecting, the
  freshest state is this plus a `view.info` RPC if needed (below).

Stash should then identify itself:

```json
{ "type": "hello", "protocol": 1,
  "client": { "name": "stash", "version": "0.29.0", "visible": true } }
```

(`name`/`version` at the top level are also accepted.) rsimgv answers:

```json
{ "type": "hello_ack", "protocol": 1, "id": "9f2c41ab77d03e51",
  "client": { "name": "stash", "version": "0.29.0" },
  "server": { "name": "rsimgv", "plugin": "au.topher.stash", "version": "26.12.1",
              "stash_url": "http://localhost:9999", "address": "ws://127.0.0.1:9876/ws" } }
```

If Stash's hello announces a `protocol` other than `1`, rsimgv closes the connection
(`1002`, "unsupported protocol N"). Treat the server's `hello` arriving as "connected" even
before `hello_ack`; send the client hello right after connecting. Stash is expected to include
its version so rsimgv's log lines name what is connected.

## Media objects and locators

Both `current_media` and the `open_media` command describe the file the same way. Every field is
always present; an unknown value is `null`:

```json
{
  "path": "/media/clip.mp4",
  "uri": "stash:///Scenes/Some Title [s12].mp4",
  "kind": "scene",
  "id": "12",
  "oshash": "0123abcd4567ef89",
  "size": 1234567,
  "filename": "Some Title [s12].mp4",
  "suggested_path": "/scenes/12"
}
```

| Field | Meaning |
| --- | --- |
| `path` | The file's **absolute** path on rsimgv's machine, or `null` when it has none (a `stash://` file read from the server). |
| `uri` | The file's address in rsimgv: a `stash:///...` address for a Stash item, otherwise a `file://` or other scheme address. Informational for Stash; rsimgv's own addressing. |
| `kind` | `"scene"` or `"image"` when the file *is* that Stash item; otherwise `null` -- a file on this computer that Stash may or may not hold. |
| `id` | That scene's or image's id in Stash, as a string; `null` with `kind`. `kind` and `id` are only ever set together. |
| `oshash` | The file's oshash as 16 lowercase hex characters (what Stash's GraphQL oshash filter takes), or `null` when unknown. In `current_media` it may be `null` even for a local file (filling it costs file IO); in an `open_media` command the sender fills it in wherever it can. |
| `size` | The file's size in bytes, or `null`. A disambiguator, never an identifier on its own. |
| `filename` | The file's name as rsimgv shows it. Informational, as `uri`. |
| `suggested_path` | When `kind` is known, that item's page path in Stash's web interface, `/scenes/<id>` or `/images/<id>`, relative to `stash_url`. A suggestion: Stash decides how to open it. |

### Identifying media: locator precedence

An `open_media` command identifies its media by whichever of these the sender knows. The
receiver resolves them in this order, in both directions:

1. **`kind` + `id`** -- authoritative. Open that scene/image; do not re-match it by path or hash.
   A `kind` with no `id` (or the reverse) is not this case: it is malformed (see below).
2. **`oshash`** -- portable across machines, containers and renames. Find the item(s) with that
   oshash; if several match, narrow by `path`, then by `size`. Still several: ambiguous.
3. **`path`** -- an absolute path. Exact on the machine that path belongs to. Narrow path
   candidates by `size` where the receiver holds both.

At least one of (1), (2) or (3) must be present and well-formed, or the command is answered
`invalid_params`. `uri`, `filename`, `suggested_path` and `size` never identify on their own.
An identifier that is present but malformed -- a non-hex or wrong-length `oshash`, a `kind` other
than `"scene"`/`"image"`, a relative `path` -- also makes the command `invalid_params` rather
than being silently skipped: the sender named something it cannot mean.

Where the receiver looks each one up is its own side's business: Stash matches oshash/path
against its library (by file path, oshash, and MD5 where it must tell same-hash files apart);
rsimgv matches a path on its own disk first and otherwise asks its configured Stash server by
oshash or by path+size, opening the local copy of a match where the file is on this computer
and the streamed `stash://` item otherwise.

## Requests: RPC and MCP calls from Stash

A request is answered by exactly one `response` with the same `id`. Requests are handled on
separate threads, so **answers can arrive out of order** -- correlate by `id`, never by arrival.
`id` is echoed verbatim (string or number). A call may legitimately take a long time (a plugin
action can wait 120 s for its own answer by), so Stash should allow at least ~130 s for a
response before calling it lost; rsimgv gives up on a host call after 130 s and answers
`timeout` instead of running it late.

```json
{ "type": "request", "id": 1, "kind": "rpc", "method": "view.info", "params": {} }
```

`params` is always a JSON object (send `{}` rather than omitting it). `kind` defaults to `"rpc"`.

### `kind: "rpc"` -- rsimgv host methods

The method runs exactly as it does over rsimgv's JSON IPC and in a plugin's
`rsimgv.host.call(method, params)`: on rsimgv's main thread, against its window, with the same
parameters and the same result. The catalogue is the one at the top of `src/services/remote.rs`
in the rsimgv repository; the methods most relevant to a Stash integration are:

| Method | Params | Result (sketch) |
| --- | --- | --- |
| `window.info` | `{}` | `{current_path, selected_file, show_sidebar, playlist_shown}` |
| `view.info` | `{}` | `{directory, filename, position, duration, width, height, fps, speed, mime_type, favourite, playing, volume, muted, repeat, slideshow, rotation, mirrored, zoom, fit, scale}` -- fails with `host_error` when the viewer is closed |
| `view.screenshot`, `view.screenshot_full`, `view.screenshot_cropped`, `view.screenshots_at` | per `remote.rs` | base64 frame data and sizes |
| `actions.list` | `{}` | `{actions: [{name, label, description, scope, contexts, ...}]}` |
| `actions.run` | `{name, value?, target?, context?}` | runs an action, e.g. `plugin.au.topher.stash.open-in-stash` |
| `files.list`, `files.selected`, `files.select`, `files.select_index`, `files.marked`, `files.search` | per `remote.rs` | folder contents / selection |
| `navigate.to`, `navigate.next`, ... | per `remote.rs` | browsing |
| `history.get` / `history.set` / `history.list` | `{path}` / `{path, rating?, ...}` / `{}` | what rsimgv holds of how a file was watched. **`path` is a local path or a URI**, as above. |
| `favourites.get` / `favourites.set` / `favourites.list` | `{paths}` / ... | favourites |
| `metadata.get`, `thumbnails.get` | `{paths, ...}` | file metadata / thumbnails |
| `playlist.get`, `tabs.list` / `tabs.open` / ..., `bookmarks.list` / ... | per `remote.rs` | playlist, tabs, bookmarks |
| `settings.get` / `settings.set` / `settings.list` / `settings.describe` | `{key}` / `{key, value}` / ... | rsimgv's settings (`remote.*` keys are refused by the handler itself) |
| `messages.show` / `messages.update` / `messages.dismiss` | `{text, level?, ...}` / ... | on-screen messages |
| `plugins.list` / `plugins.reload` | `{}` / `{id}` | this plugin included |

So Stash can, for example, ask what is playing (`view.info`), rate the viewed item
(`history.set` with the item's `path`/`uri` from a notification or `current_media`), or run any
action by name. Errors come back as `host_error` with the host method's message (the same texts
the IPC returns); a non-object `params` is `invalid_params` before anything runs.

### `kind: "mcp"` -- MCP calls, proxied to rsimgv's MCP server

`method` is an MCP JSON-RPC method (`initialize`, `ping`, `tools/list`, `tools/call`, or a
notification such as `notifications/initialized`) and `params` its params. The plugin hands the
whole JSON-RPC message to rsimgv's **built-in MCP server** (`src/services/mcp.rs`, documented in
`docs/MCP.md` in the rsimgv repository) over its HTTP endpoint and wraps the answer back. It is
deliberately a proxy: the tool catalogue (62 tools by default), their schemas, the read-only
switch, the excluded actions and settings, and the `allow-raw-methods` gate are that server's,
in one place, and apply unchanged over the websocket.

Consequences:

- An MCP call over the websocket **needs that server enabled**
  (Preferences -> Integration -> MCP server). If it is not reachable, the answer is an error
  response with code `mcp_unavailable` naming the configured `mcp_url` -- RPC calls still work.
- The inner MCP `id` sent to that server is the envelope `id`; the envelope answer's `result` is
  the MCP `result` object verbatim (for `tools/call`, its `content`/`structuredContent`/`isError`
  shape included -- tool failures arrive as MCP results with `isError: true`, not as envelope
  errors). A JSON-RPC error from the MCP server becomes an envelope error with code `mcp_error`,
  the MCP message, and the numeric code in an extra `mcp_code` field.
- A request with **no `id`** is treated as an MCP notification: forwarded, never answered.
- If the MCP server has a token, set the plugin's MCP token setting (it is sent as
  `Authorization: Bearer ...`); Stash does not need it.

### Bare shapes, for clients that already speak them

Two un-enveloped shapes are recognised and answered un-enveloped, so an off-the-shelf client can
use this socket as its transport:

- **Bare RPC:** `{"id": 1, "method": "view.info", "params": {}}` -- the JSON IPC shape. Answered
  `{"id": 1, "result": {...}}` or `{"id": 1, "error": {"code": ..., "message": ...}}`.
- **Bare MCP:** any message with `"jsonrpc": "2.0"` is forwarded whole to the MCP server and its
  answer (if any) returned whole.

Prefer the enveloped form in new Stash code; the bare shapes exist so the transport choice is
not a fork in the protocol.

### Error responses

```json
{ "type": "response", "id": 1, "kind": "rpc",
  "error": { "code": "host_error", "message": "the viewer is not open" } }
```

| `code` | Meaning |
| --- | --- |
| `invalid_json` | The frame was not JSON (or not an object). Connection stays open. |
| `invalid_request` | No `id`, no/unknown `type` shape, an unknown `kind`, or a command sent the wrong way. |
| `invalid_params` | `params` was not a JSON object. |
| `host_error` | The host method failed; `message` is its error text. |
| `timeout` | The call did not answer within 130 s and was dropped, not run late. |
| `mcp_unavailable` | The built-in MCP server could not be reached (see above). |
| `mcp_error` | The MCP server answered a JSON-RPC error; numeric code in `mcp_code`. |
| `unsupported_command` | A `command` named something the receiver does not implement (commands only). |

## Notifications: what the viewer is doing

rsimgv forwards the events the plugin subscribes to, as they happen, to every connected Stash:

```json
{ "type": "notification", "event": "viewer.item_changed",
  "data": { "path": "/media/clip.mp4", "uri": "file:///media/clip.mp4" } }
```

| `event` | `data` |
| --- | --- |
| `viewer.opened`, `viewer.item_changed` | `{path: string \| null, uri: string}` -- the item now shown (`path` is null for a `stash://` item). |
| `viewer.closed` | `{}` -- the viewer is no longer showing anything; a following `current_media` would be `null`. |
| `history.changed` | `{path, hash, rating, views, watched_seconds, plays, heat, heat_part_seconds}` -- what rsimgv holds of the file, `path` in the stored form `history.get` takes. |
| `favourites.changed` | `{path, favourite}` -- `path` as `favourites.get` takes it; `favourite` whether it now is one. |

There is no replay beyond the `hello`'s `current_media`: a Stash that connects mid-viewing learns
the current item from `hello`, then follows the notifications. Stash may also send
`notification` messages of its own; rsimgv logs them and does nothing with them.

## Commands: opening media in both directions

Commands are how either side asks the other to act. `open_media` opens media in the receiver's
viewer, `refresh_media` refreshes what the receiver shows of a file after the sender changed
something about it, and the `focus_tab` family brings the receiving tab to the front.
`open_media` and `refresh_media` run both ways:

```json
{ "type": "command", "id": "cmd-3", "command": "open_media",
  "params": { "media": { "path": "/media/clip.mp4", "uri": "stash:///Scenes/Some Title [s12].mp4",
                          "kind": "scene", "id": "12", "oshash": "0123abcd4567ef89",
                          "size": 1234567, "filename": "Some Title [s12].mp4",
                          "suggested_path": "/scenes/12" },
              "timestamp": 94.5,
              "playlist": { "items": [ { "...": "media locators, in queue order" } ],
                            "current": 0 } } }
```

- `params.media` is the locator above: sender fills in every identifier it knows, the receiver
  resolves by the precedence there (kind/id, then oshash, then absolute path).
- `params.timestamp` is a position in seconds from the start of the media, or `null`/absent
  for "wherever it opens". rsimgv sends it as an **integer** (its viewer's position, truncated
  to whole seconds); receivers should accept any non-negative number. A negative or
  non-numeric timestamp is `invalid_params`.
- `params.playlist` is an optional queue to open the media with:
  `{items: [<media locator>, ...], current: <index>}`. `items` is the queue in order (1 to 1000
  locators, each validated as `params.media` is -- a malformed item is `invalid_params` for the
  whole command). `current` is an index into `items` and may be absent/`null`; the media being
  opened is always the item that starts playing, at its place in the queue (see the reply's
  `playlist.current`). The receiver resolves each item as it resolves `params.media`, drops
  ones that resolve nowhere (counted as `skipped` in the reply), and puts the opened item into
  the queue at `current`'s place if the list does not already hold it. `params` may grow
  further fields later; receivers ignore ones they do not know. Today `timestamp` and
  `playlist` are the defined parameters.
- The command's `id` correlates the answer exactly as a request's does. rsimgv names its own
  command ids `cmd-1`, `cmd-2`, ...; a sender's ids are echoed verbatim either way. Opening can
  take a while -- a folder may still be listing (a large Stash category especially), and the
  receiver retries selecting its item for up to about a minute rather than answering early --
  so allow at least that long for a command answer, as with a request.

**Whoever receives a command must answer it** with a `response` carrying its `id`, even to
decline -- an unanswered command is invisible to the user:

```json
{ "type": "response", "id": "cmd-3", "kind": "command",
  "result": { "opened": true, "kind": "scene", "id": "12",
              "path": "/media/clip.mp4", "timestamp_applied": true } }
```

| Result field | Meaning |
| --- | --- |
| `opened` | Whether the media was opened. |
| `kind`, `id` | What was opened, when the receiver identified it as a scene/image. Echo the sender's when they named it; report the matched item's when they matched by oshash/path. |
| `path`, `uri` | Where the receiver opened it from, when it knows: its local `path` and/or its own `uri` for the item. Either may be absent/`null`. |
| `timestamp_applied` | Whether a requested `timestamp` was actually sought to. `false` when none was requested, the media is a picture, or the seek failed/was clamped away -- `opened` stays `true` regardless. A timestamp past the end is the receiver's player to clamp; report what happened. |
| `playing` | Whether the opened media is playing when the receiver answers: `true`/`false` for a video (the receiver begins playing a video it opens, unpausing one that was paused), `null` for a picture. |
| `playlist` | Present when a `playlist` was sent: `{count, current, skipped, changed}` -- the queue as the receiver set it: how many items it holds, the index playing started from, how many sent items resolved nowhere and were dropped, and whether the receiver's playlist items were changed for it (where it already held that queue, they are not). |
| `reason` | Present when `opened` is `false`: `"no-match"` (no item answers to the locator), `"ambiguous"` (several do and narrowing by path/size did not settle it), or `"not-found"` (a kind/id was named that the receiver does not have -- a stale id). **Do not guess** between candidates; `opened: false` is a normal outcome, answered as a result, not an error. |

An `error` response is for a command that could not be carried out at all or was malformed:
`invalid_params` (no usable identifier, a malformed one, a bad `timestamp`) and
`unsupported_command` for a command name the receiver does not know. The connection stays up
either way.

### `open_media` from rsimgv to Stash

Sent when the user runs the plugin's **Open in Stash** action
(`plugin.au.topher.stash.open-in-stash`, also runnable via `actions.run` over RPC) while a media
file is in the viewer (or selected while browsing). rsimgv fills the locator as fully as it can:

- a `stash://` file carries its `kind`/`id` (and `suggested_path`), so Stash opens that item
  directly -- resolving it against the server's own base address, or navigating its UI to it,
  is Stash's choice;
- a file on this computer carries its absolute `path`, `size`, and `oshash`, for Stash to match
  against its library (oshash first, narrowing by path/size, MD5 where hashes collide);
- `timestamp` is the viewer's current position for a video as integer seconds, `null` for a
  picture, so Stash can open the same moment the user is watching.
- when the media is a playlist item, the whole playlist goes with it as `params.playlist` with
  `current` at that item; when at least two items are marked in the browse view, the marked
  items go as the queue instead (in tab order, `current` at the opened media where it is among
  them). A single item with neither sends no `playlist`. Stash should set its queue from it as
  the inbound section below describes for rsimgv, and start playing from the opened item.
- **taking over:** once a Stash is reached, rsimgv pauses its viewer, and Stash focuses its tab
  as it opens the page -- the file plays on one side only, where the user is taken.

These commands go to one Stash -- the one whose tab is on screen (the most recently seen visible
one), else the most recently connected -- and that Stash answers; when it does not hold the
item, `{opened: false, reason: "no-match"}` is the honest answer for it.

### `open_media` from Stash to rsimgv

Stash sends the same command to have rsimgv open the media in its viewer -- say, from a scene
page's "watch in rsimgv" button. Only the connection it was sent on is answered; nothing is
broadcast. rsimgv resolves the locator in the same precedence:

- **`kind`/`id`:** opens that scene/image from the Stash server the plugin is configured with.
  An id that server does not have answers `{opened: false, reason: "not-found"}`.
- **`oshash`:** asks that server for the item by oshash (narrowing by `path`/`size`), then opens
  the file's local copy when the same file is on this computer, else the streamed item.
- **`path`:** opens the absolute path if it exists on this machine; otherwise asks the server
  by path (and `size`) and opens a match as above. Neither: `{opened: false, reason: "no-match"}`.
- **`timestamp`:** after opening, rsimgv seeks the viewer to it and reports
  `timestamp_applied` honestly (a picture never applies).
- **`playlist`:** where the resolved queue differs from rsimgv's playlist, the playlist is
  **replaced** by it in one change (its previous contents are gone); where the queue is the
  playlist it already holds, in that order, the playlist is left exactly as it is. Playing
  begins from the opened item at its place in the queue, and the reply's `playlist` reports
  `{count, current, skipped, changed}` (`changed` says whether the items were replaced). With
  no `playlist`, the playlist is left as it is. Where the opened item is already the one
  showing, it is not loaded again either way: it is linked to the queue at its place there --
  so the viewer's previous/next steps follow the playlist's items, not the folder's -- and a
  `timestamp` seeks it where it stands.
- **playing and focus:** opening a video in rsimgv begins playing it (unpausing it if it was
  paused); the reply's `playing` says whether it is playing when rsimgv answers. rsimgv also
  presents its window as it opens, taking focus from Stash -- and Stash's player pauses as its
  button sends the file, so it plays on one side only, where the user is taken.

This grants Stash nothing RPC does not: over `kind: "rpc"` it could already navigate, select,
toggle the viewer and seek step by step. The command is the single-call form of that, and the
form to prefer. It is under the same authentication as everything else on this socket: whoever
can connect (loopback, token when set) can ask rsimgv to open files -- see the security notes
at the top.

### `refresh_media` -- refreshing what the other side shows of a changed file

Sent when something about a media file changed on the sender's side -- Stash's scene editor
saving a new title, tags, performers, thumbnail or file; rsimgv's viewer holding a file Stash has
since changed -- so the receiver refreshes what it holds rather than keeping what is now stale.
Both directions use the same shape:

```json
{ "type": "command", "id": "stash-cmd-1", "command": "refresh_media",
  "params": { "media": { "kind": "scene", "id": "12", "path": "/media/clip.mp4" } } }
```

- `params.media` is the locator above; this command carries no `timestamp` or `playlist`.
- The receiver resolves the locator as it resolves `open_media`'s, and acts when what it
  shows is that file -- matched by absolute `path`, `oshash`, or the same `kind`/`id`, so a
  file renamed or moved is still recognised as the file being shown.
- rsimgv asks the Stash server afresh for the scene or image (by the locator's `kind`/`id`, or
  else by its `oshash` or `path`), keeps the fresh title, tags, performers, rating, plays and
  time watched in place of what it remembered, and fills everything it shows of the item in
  again: the status bar's title, tags, performers, size and metadata, its rating, views and
  watched time, the info overlay, the browse view's item, the playlist's and thumbnail bar's
  title, and its kept remote metadata. The video is not reloaded. Stash refetches the scene's
  page and reloads its player when the refreshed scene is the one on screen.
- The answer: `{refreshed: true, kind, id, path}` when the metadata was refreshed, or
  `{refreshed: false, reason}` -- `"no-match"` (nothing answers to the locator), `"ambiguous"`
  (more than one server item answers to it), `"not-shown"` (the receiver is not showing that
  file -- nothing stale to refresh), or the server request or viewer refresh's own failure.
- Stash sends `refresh_media` after its scene editor saves; rsimgv sends it from its **Refresh
  in Stash** action (`plugin.au.topher.stash.refresh-in-stash`) for the file in the viewer.
  Like `open_media`, these commands go to the visible Stash client, not to every one.

### `focus_tab`, `focus_window`, `focus_client` -- bringing the tab forward

Sent by rsimgv's **Focus Stash** action (`plugin.au.topher.stash.focus-stash`) while a Stash
client is connected:

```json
{ "type": "command", "id": "cmd-9", "command": "focus_tab", "params": {} }
```

`focus_window` and `focus_client` are accepted as aliases. The command goes to the visible
client like the others; the Stash Focus browser extension -- whose page hook observes the
incoming commands -- focuses the tab that last received `open_media`, whichever tab that is.
Stash answers `{focused: true}` once a client is reached: the answer says the command landed,
not that the tab came forward -- the extension's background script does the focusing.

## Heartbeats and reconnecting

- rsimgv sends a **WebSocket ping frame every ~25 s**; Stash's websocket library should answer
  with pong automatically (if Stash implements framing by hand, echo the payload). It also
  answers any ping Stash sends the same way.
- Either side may send the application form
  `{type: "ping", id: ..., time}`, answered by `{type: "pong", id, time}` with the same `id`.
- If rsimgv hears nothing from a connection for **75 s** it closes it (`1001`,
  "no word for a while"). Any frame -- pong, message, ping -- counts as hearing from Stash.
- Close codes rsimgv uses: `1000` normal, `1001` going away (rsimgv/plugin stopping, silent
  connection, failed send), `1002` protocol (bad framing, unsupported protocol version),
  `1003` non-text frame, `1007` not UTF-8, `1009` message over the size cap. Handshake refusals
  are HTTP statuses instead (401/403/404/400, above) because they happen before the socket
  exists.
- **Reconnecting is Stash's job:** when the socket closes or the dial fails, retry with back-off
  (starting around a second, doubling to a ceiling of ~30 s is fine -- rsimgv may simply not be
  running yet, or the plugin may be toggled). On every reconnect, expect a fresh `hello` with a
  new connection `id`, send the client hello again, and re-learn state from that hello's
  `current_media` rather than assuming anything survived.

## A short session

```
Stash -> (connect ws://127.0.0.1:9876/ws, subprotocol rsimgv-stash-v1)
rsimgv -> {"type":"hello","protocol":1,"id":"ab12…","server":{"name":"rsimgv","version":"26.12.1","stash_url":"http://localhost:9999",…},"current_media":{…scene 12…}}
Stash -> {"type":"hello","protocol":1,"client":{"name":"stash","version":"0.29.0"}}
rsimgv -> {"type":"hello_ack",…}
Stash -> {"type":"request","id":1,"kind":"rpc","method":"view.info","params":{}}
rsimgv -> {"type":"response","id":1,"kind":"rpc","result":{…}}
Stash -> {"type":"request","id":2,"kind":"mcp","method":"tools/list","params":{}}
rsimgv -> {"type":"response","id":2,"kind":"mcp","result":{"tools":[…]}}
rsimgv -> {"type":"notification","event":"viewer.item_changed","data":{"path":null,"uri":"stash:///Scenes/… [s13].mp4"}}
(user runs Open in Stash)
rsimgv -> {"type":"command","id":"cmd-1","command":"open_media","params":{"media":{…,"kind":"scene","id":"13","oshash":"0123…","size":…,"suggested_path":"/scenes/13"},"timestamp":610.5}}
Stash -> {"type":"response","id":"cmd-1","kind":"command","result":{"opened":true,"kind":"scene","id":"13","timestamp_applied":true}}
(user clicks "watch in rsimgv" on scene 12 at 1:34)
Stash -> {"type":"command","id":"open-1","command":"open_media","params":{"media":{"kind":"scene","id":"12","oshash":"89ab…","path":null},"timestamp":94}}
rsimgv -> {"type":"response","id":"open-1","kind":"command","result":{"opened":true,"kind":"scene","id":"12","uri":"stash:///… [s12].mp4","timestamp_applied":true}}
```

## Checklist for the Stash side

1. Dial `ws://<host>:<port>/ws` (configurable; default `127.0.0.1:9876`), offer subprotocol
   `rsimgv-stash-v1`, present the token if the user configured one (header, as above).
2. Read loop dispatching on `type`; keep a pending-request map by `id` with generous timeouts
   (>130 s); tolerate out-of-order responses and unknown types/fields.
3. On `hello`: record connection state + `server.stash_url`/`current_media`; send the client
   `hello` with name/version. On socket close: mark disconnected, reconnect with back-off.
4. Answer websocket pings (library default); optionally app-ping to monitor. Never send binary;
   keep messages under 1 MiB.
5. `request` is the only kind Stash sends for calls; use `kind: "rpc"` for host methods and
   `kind: "mcp"` for tools, or the bare shapes where a stock client demands them. Stash sends
   `command` only for `open_media` (below).
6. Implement `open_media` both ways: receiving it, resolve the locator by kind/id, then
   oshash (narrowed by path/size), then absolute path -- never guess between candidates --
   seek to `timestamp` when one is given, and always answer with a `response` reporting
   `opened`, the kind/id opened, `timestamp_applied`, and a `reason` (`no-match`,
   `ambiguous`, `not-found`) when nothing was opened. Sending it, fill in every identifier
   you know. Decline unknown commands with `unsupported_command` without dropping the
   connection.
7. Surface connection state in Stash's UI from the socket itself: connected after `hello`,
   disconnected on close. That is the monitoring this connection exists for.

## Where things live in rsimgv

- The server: `data/plugins/au.topher.stash/stash_ws.py` (the handshake, framing, dispatch,
  heartbeat, and the MCP proxy), wired up in `plugin.py` next to it.
- Host methods: `src/services/remote.rs` (catalogue in its header comment). MCP tools:
  `src/services/mcp.rs` and `docs/MCP.md`.
- The plugin's own actions: `plugin.au.topher.stash.export-all` and
  `plugin.au.topher.stash.open-in-stash`.