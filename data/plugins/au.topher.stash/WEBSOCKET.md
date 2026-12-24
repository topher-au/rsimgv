# The rsimgv <-> Stash websocket

This document is the contract for the websocket between the rsimgv **Stash plugin**
(`au.topher.stash`, `stash_ws.py` in this directory) and a Stash server that wants to talk to a
running rsimgv. It is written so the Stash side can be implemented from it alone: the rsimgv side
is implemented and described here; where a behaviour is Stash's to choose, this file says what
rsimgv expects back.

Protocol version **1**. Everything is JSON text frames over RFC 6455 WebSocket.

## Roles and shape

- **rsimgv listens; Stash connects.** The plugin is the WebSocket *server*. Stash is the client:
  it dials rsimgv, keeps the connection open, and reconnects when it drops. (This is the reverse
  of the usual Stash-client arrangement, so do not assume Stash is the listening side.)
- The connection is **bidirectional**: Stash sends requests and rsimgv answers them; rsimgv sends
  notifications (what the viewer shows) and commands (things rsimgv wants Stash to do, such as
  opening the media in the viewer) and Stash answers those.
- **Several Stash clients may connect at once.** Notifications and commands are broadcast to all
  of them. A request is answered only to the client that sent it.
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
| `command` | rsimgv -> Stash | Something rsimgv wants Stash to do. Answered by `response`. |
| `response` | both | Correlates by `id` to a `request` or a `command`. |
| `notification` | both | Fire-and-forget. rsimgv -> Stash carries viewer events; Stash -> rsimgv is logged only. |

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
  "client": { "name": "stash", "version": "0.29.0" } }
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

## Media objects

Both `current_media` and the `open_media` command describe the file the same way:

```json
{
  "path": "/media/clip.mp4",
  "uri": "stash:///Scenes/Some Title [s12].mp4",
  "kind": "scene",
  "id": "12",
  "filename": "Some Title [s12].mp4",
  "suggested_path": "/scenes/12"
}
```

| Field | Meaning |
| --- | --- |
| `path` | The file's path on rsimgv's machine, or `null` when it has none (a `stash://` file read from the server). |
| `uri` | The file's address in rsimgv: a `stash:///...` address for a Stash item, otherwise a `file://` or other scheme address. |
| `kind` | `"scene"` or `"image"` when the file *is* that Stash item (its address named it); otherwise `null` -- a file on this computer that Stash may or may not hold. |
| `id` | That scene's or image's id in Stash, as a string; `null` with `kind`. |
| `filename` | The file's name as rsimgv shows it. |
| `suggested_path` | When `kind` is known, that item's page path in Stash's web interface, `/scenes/<id>` or `/images/<id>`, relative to `stash_url`. A suggestion: Stash decides how to open it. |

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

## Commands: what rsimgv wants Stash to do

```json
{ "type": "command", "id": "cmd-3", "command": "open_media",
  "params": { "media": { "...": "a media object, above" },
              "suggested_path": "/scenes/12" } }
```

Stash **must answer** every command with a `response` carrying the command's `id` (rsimgv logs
the answer; an unanswered command is invisible to the user, so answer even to decline):

```json
{ "type": "response", "id": "cmd-3", "kind": "command",
  "result": { "opened": true, "kind": "scene", "id": "12" } }
```

or with an `error` object when it could not do it at all. Commands today:

### `open_media`

Sent when the user runs the plugin's **Open in Stash** action
(`plugin.au.topher.stash.open-in-stash`, also runnable via `actions.run` over RPC) while a media
file is in the viewer (or selected while browsing). `params.media` is the media object above,
`params.suggested_path` repeats `media.suggested_path`. What Stash does with it, by case:

- **`media.kind` is `"scene"` or `"image"` (an `id` is present):** open that item. The item is
  identified -- trust `kind`/`id`, do not re-match it by path. `suggested_path` is its page in
  the web interface; resolving it against the server's own base address (or navigating its UI
  to the item) is Stash's choice. Answer `{opened: true, kind, id}` once opened (or as good as:
  queued/shown), echoing the kind and id used.
- **`media.kind` is `null` (a file on rsimgv's computer):** Stash has only `path`, `uri` and
  `filename`. Match it the way the plugin's sync matches files to scenes: by the file's path on
  this computer, then by oshash (and MD5 to tell same-hash files apart) where the hashes are
  available. If exactly one scene/image matches, open it and answer as above with its kind/id.
  If none matches -- or several do and it cannot tell them apart -- **do not guess**: answer
  `{opened: false, reason: "no-match"}` (or `"ambiguous"`), as a result, not an error. rsimgv
  treats `opened: false` as a normal outcome and only logs it.
- An answer about a command for a scene the server does not have (stale id) is an `error`
  response; there is no other command-specific error vocabulary.

Unknown future commands: answer an error response (`unsupported_command` is a sensible code) and
carry on; the connection stays up. Commands are broadcast: if two Stash instances are connected,
both receive `open_media` and both should act (that is also how a mismatch of `stash_url` in
the hello can be avoided -- only the Stash whose address the plugin names should act, and it can
tell from the hello it was sent).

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
rsimgv -> {"type":"command","id":"cmd-1","command":"open_media","params":{"media":{…,"kind":"scene","id":"13",…},"suggested_path":"/scenes/13"}}
Stash -> {"type":"response","id":"cmd-1","kind":"command","result":{"opened":true,"kind":"scene","id":"13"}}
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
   `kind: "mcp"` for tools, or the bare shapes where a stock client demands them.
6. On `command`: implement `open_media` (above), always answer with a `response` -- including
   `{opened: false, reason: …}` for a local file Stash cannot match -- and ignore/decline
   unknown commands without dropping the connection.
7. Surface connection state in Stash's UI from the socket itself: connected after `hello`,
   disconnected on close. That is the monitoring this connection exists for.

## Where things live in rsimgv

- The server: `data/plugins/au.topher.stash/stash_ws.py` (the handshake, framing, dispatch,
  heartbeat, and the MCP proxy), wired up in `plugin.py` next to it.
- Host methods: `src/services/remote.rs` (catalogue in its header comment). MCP tools:
  `src/services/mcp.rs` and `docs/MCP.md`.
- The plugin's own actions: `plugin.au.topher.stash.export-all` and
  `plugin.au.topher.stash.open-in-stash`.