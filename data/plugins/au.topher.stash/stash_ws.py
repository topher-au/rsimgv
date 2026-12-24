"""A WebSocket listener that lets a Stash server talk to rsimgv while rsimgv runs.

Stash connects in, as a WebSocket client, to ``ws://<bind>:<port>/ws`` (the settings name the address; 127.0.0.1:9876 by
default). The wire format is JSON text frames: see WEBSOCKET.md in this directory for the whole protocol -- that file is
written for whoever implements the Stash side. In short:

- rsimgv announces itself with a ``hello`` message and keeps the connection breathing with WebSocket pings;
- Stash can run rsimgv's host methods over it (``kind: "rpc"``), exactly as the JSON IPC and ``rsimgv.host.call`` do, and
  can run MCP calls over it (``kind: "mcp"``), which are handed on to rsimgv's built-in MCP server, so the tools, the
  read-only switches and the exclusions there are the ones that apply;
- rsimgv tells Stash what the viewer shows (the plugin's events, as ``notification`` messages) and can send it
  ``command`` messages -- the **Open in Stash** action sends ``open_media`` -- to which Stash answers with a ``response``.

Only the standard library is used: the WebSocket handshake and framing (RFC 6455) are done here, on sockets, so the
plugin needs no library rsimgv does not already have. Host calls must run on the GTK main thread, so a request arriving
on a connection thread is handed to it with ``rsimgv.ui.idle_add`` and the thread waits for the answer.
"""

import base64
import hashlib
import hmac
import ipaddress
import json
import secrets
import socket
import threading
import time
import urllib.error
import urllib.parse
import urllib.request

import rsimgv

# The protocol version the hello messages name. Stash is told to answer in kind, and a connection that announces
# another version is closed.
PROTOCOL = 1
# The WebSocket subprotocol a client may offer to name this protocol.
SUBPROTOCOL = "rsimgv-stash-v1"
# Where Stash connects. "/" is accepted as well as "/ws".
PATHS = ("/", "/ws")
# The largest message accepted from Stash, in bytes. Answers from rsimgv can be far larger (a screenshot), so sends
# are not capped at this.
MAX_MESSAGE = 1024 * 1024
# The largest handshake (request line and headers) accepted, in bytes.
MAX_HEADER = 64 * 1024
# How long a host call may take before its answer is given up on: a little past the 120 seconds a plugin action may
# wait for its own answer by, and the same span the built-in MCP server allows a tool.
CALL_TIMEOUT = 130
# How often an idle connection is pinged, and how long it may stay silent before it is dropped.
PING_EVERY = 25
SILENT_FOR = 75
# Host names that count as this machine for the bind, Host and Origin checks, as in the built-in MCP server.
LOOPBACK = ("localhost", "::1")

GUID = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11"


def is_loopback(address):
    """Whether ``address`` is this machine only: localhost, or a loopback address."""
    if address in LOOPBACK:
        return True
    try:
        return ipaddress.ip_address(address).is_loopback
    except ValueError:
        return False


def host_of(value):
    """The host name in a Host or Origin value, lowercased and without its port."""
    text = str(value or "")
    for scheme in ("http://", "https://", "ws://", "wss://"):
        if text.lower().startswith(scheme):
            text = text[len(scheme):]
            break
    text = text.split("/")[0].rsplit("@", 1)[-1]
    if text.startswith("["):
        end = text.find("]")
        return text[1:end].lower() if end > 0 else text.lower()
    return text.split(":")[0].lower()


class McpUnavailable(Exception):
    """The built-in MCP server could not be reached."""


class CommandError(Exception):
    """A command from Stash that cannot be carried out, answered with this error code and message."""

    def __init__(self, code, message):
        super().__init__(message)
        self.code = code
        self.message = message


class Buffered:
    """A socket with the bytes read past what was asked for kept for the next read: the handshake and the first
    frames can arrive together, and a frame read must never swallow the start of the next one."""

    def __init__(self, sock):
        self.sock = sock
        self.buffer = bytearray()

    def _fill(self):
        chunk = self.sock.recv(65536)
        if not chunk:
            raise ConnectionError("the connection closed")
        self.buffer += chunk

    def exact(self, count):
        while len(self.buffer) < count:
            self._fill()
        out = bytes(self.buffer[:count])
        del self.buffer[:count]
        return out

    def until(self, marker, limit):
        while True:
            at = self.buffer.find(marker)
            if at >= 0:
                out = bytes(self.buffer[:at])
                del self.buffer[:at + len(marker)]
                return out
            if len(self.buffer) > limit:
                raise ValueError("the headers are too large")
            self._fill()


class Connection:
    """One Stash client. Frames are read on its own thread; sends from any thread are held together by a lock."""

    def __init__(self, server, sock, address):
        self.server = server
        self.sock = sock
        self.buffered = Buffered(sock)
        self.address = address
        self.id = secrets.token_hex(8)
        self.client = {}
        # Whether this client's Stash tab is on screen, and when it last was: a command from
        # rsimgv goes to the visible client first (see pick_target).
        self.visible = False
        self.seen_visible = 0.0
        self.last_seen = time.monotonic()
        self.last_ping = 0.0
        self.send_lock = threading.Lock()
        self.closed = False

    def close(self, code=1001, reason=""):
        if self.closed:
            return
        self.closed = True
        try:
            payload = code.to_bytes(2, "big") + str(reason).encode("utf-8", "replace")[:120]
            self.frame(8, payload)
        except Exception:
            pass
        try:
            self.sock.shutdown(socket.SHUT_RDWR)
        except Exception:
            pass
        try:
            self.sock.close()
        except Exception:
            pass

    def frame(self, opcode, payload):
        """Writes one unmasked server frame: the final bit set, never fragmented. Clients mask theirs; servers do not."""
        head = bytes([0x80 | opcode])
        length = len(payload)
        if length < 126:
            head += bytes([length])
        elif length <= 0xFFFF:
            head += bytes([126]) + length.to_bytes(2, "big")
        else:
            head += bytes([127]) + length.to_bytes(8, "big")
        with self.send_lock:
            self.sock.sendall(head + payload)

    def send(self, message):
        """Writes ``message``, a dict, as one JSON text frame. False if the connection is gone."""
        if self.closed:
            return False
        try:
            self.frame(1, json.dumps(message).encode())
            return True
        except Exception:
            self.close(1001, "send failed")
            return False

    def read_message(self):
        """The next whole text message from Stash, or None when the connection ends.

        Ping frames are answered with pong frames of the same payload, pong frames only refresh how long Stash has
        been silent, and a fragmented message is put together before it is handed on. Anything the protocol does not
        allow -- an unmasked frame, a binary frame, a message past the size limit -- closes the connection.
        """
        fragments = bytearray()
        fragmenting = False
        while True:
            first, second = self.buffered.exact(2)
            fin, opcode = first >> 7, first & 0x0F
            masked, length = second >> 7, second & 0x7F
            if first & 0x70:
                self.close(1002, "reserved bits set")
                return None
            if length == 126:
                length = int.from_bytes(self.buffered.exact(2), "big")
            elif length == 127:
                length = int.from_bytes(self.buffered.exact(8), "big")
            if not masked:
                self.close(1002, "client frames must be masked")
                return None
            mask = self.buffered.exact(4)
            payload = bytearray(self.buffered.exact(length)) if length else bytearray()
            for index in range(len(payload)):
                payload[index] ^= mask[index % 4]
            self.last_seen = time.monotonic()
            if opcode == 8:
                self.close(int.from_bytes(payload[:2], "big") if len(payload) >= 2 else 1000, "")
                return None
            if opcode == 9:
                try:
                    self.frame(10, bytes(payload))
                except Exception:
                    self.close(1001, "send failed")
                    return None
                continue
            if opcode == 10:
                continue
            if opcode == 2:
                self.close(1003, "text frames only")
                return None
            if opcode == 1:
                if fragmenting:
                    self.close(1002, "a new message inside a fragmented one")
                    return None
                fragments = payload
            elif opcode == 0:
                fragments += payload
            else:
                self.close(1002, "unknown opcode")
                return None
            if len(fragments) > MAX_MESSAGE:
                self.close(1009, "message too big")
                return None
            if not fin:
                fragmenting = True
                continue
            fragmenting = False
            try:
                text = bytes(fragments).decode("utf-8")
            except UnicodeDecodeError:
                self.close(1007, "not utf-8")
                return None
            fragments = bytearray()
            return text


class StashWebSocketServer:
    """Listens for Stash, and carries the messages in WEBSOCKET.md in both directions.

    ``config`` is the plugin's config; ``stash_url`` is the address of the Stash web interface being served, told to
    Stash in the hello so it can recognise its own server. The media the viewer currently shows is whatever the
    plugin last passed to set_current; it is told to Stash in the hello and in the open_media command.
    """

    def __init__(self, config, stash_url="", on_command=None):
        # Handles commands Stash sends (open_media today): called on a connection thread with (command, params),
        # and its returned dict is the answer's result. None refuses every command as unsupported.
        self.on_command = on_command
        self.enabled = bool(config.get("websocket_enabled", True))
        self.bind = str(config.get("websocket_bind") or "127.0.0.1").strip()
        try:
            self.port = int(config.get("websocket_port") or 9876)
        except (TypeError, ValueError):
            self.port = 9876
        self.port = max(1, min(65535, self.port))
        self.token = str(config.get("websocket_token") or "").strip()
        self.mcp_url = str(config.get("mcp_url") or "http://127.0.0.1:8765/mcp").strip()
        self.mcp_token = str(config.get("mcp_token") or "").strip()
        self.stash_url = stash_url
        self.address = "ws://" + self.bind + ":" + str(self.port) + "/ws"
        self.error = None
        self.listener = None
        self.thread = None
        self.heartbeat_thread = None
        self.stopped = True
        self.current = None
        self.connections = []
        self.lock = threading.Lock()
        self.command_count = 0
        self.waiters = {}

    def start(self):
        """Starts listening, if the settings ask for it. A non-loopback listen needs a token. True when Stash can connect."""
        if not self.enabled:
            return False
        if not is_loopback(self.bind) and not self.token:
            self.error = "set a websocket token before listening on " + self.bind
            rsimgv.host.log("warning", "Stash websocket: not listening: " + self.error)
            return False
        try:
            listener = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
            listener.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
            listener.bind((self.bind, self.port))
            listener.listen(16)
            listener.settimeout(0.2)
        except OSError as exc:
            self.error = "could not listen on " + self.address + ": " + str(exc)
            rsimgv.host.log("warning", "Stash websocket: " + self.error)
            return False
        self.listener = listener
        self.stopped = False
        self.error = None
        self.thread = threading.Thread(target=self.accept_loop, daemon=True, name="stash-websocket-accept")
        self.thread.start()
        self.heartbeat_thread = threading.Thread(target=self.heartbeat_loop, daemon=True, name="stash-websocket-heartbeat")
        self.heartbeat_thread.start()
        rsimgv.host.log("info", "Stash websocket: listening on " + self.address)
        return True

    def stop(self):
        self.stopped = True
        for done, answer in list(self.waiters.values()):
            answer.setdefault("error", "the Stash plugin stopped")
            done.set()
        self.waiters.clear()
        with self.lock:
            connections, self.connections = self.connections, []
        for connection in connections:
            connection.close(1001, "rsimgv is closing the Stash websocket")
        if self.listener is not None:
            try:
                self.listener.close()
            except Exception:
                pass
            self.listener = None
        # Releasing the listener here means the port is free at once: a reload rebinds it straight away.
        for thread in (self.thread, self.heartbeat_thread):
            if thread is not None:
                thread.join(timeout=2)
        self.thread = None
        self.heartbeat_thread = None

    def set_current(self, media):
        """Remembers the media the viewer shows now (or None), as told to Stash on connecting and in open_media."""
        self.current = media

    def notify_event(self, name, data):
        """Tells every connected Stash what the viewer did, as the plugin's events arrive."""
        self.broadcast({"type": "notification", "event": name, "data": data})

    def pick_target(self):
        """The connection a command goes to. Several Stash clients may be connected: the
        command goes to the one whose Stash is on screen -- the most recently seen visible
        among them -- and to the most recently connected client when none is visible. With a
        single client that is simply the one client."""
        with self.lock:
            connections = [c for c in self.connections if not c.closed]

        def rank(pair):
            index, connection = pair
            # Visible first; then the most recently seen visible; connection order breaks
            # every tie (a later connection ranks higher), so this is deterministic.
            return (connection.visible, connection.seen_visible, index)

        return max(enumerate(connections), key=rank)[1] if connections else None

    def send_command(self, command, params):
        """Sends a command rsimgv wants Stash to act on, to the one client that should act:
        the visible Stash first, else the most recently connected (pick_target). Returns
        whether a client was reached."""
        with self.lock:
            self.command_count += 1
            ident = "cmd-" + str(self.command_count)
        target = self.pick_target()
        if target is None:
            return 0
        return 1 if target.send({"type": "command", "id": ident, "command": command, "params": params}) else 0

    def send_refresh_media(self, media):
        """Tells Stash a media file needs refreshing -- Stash re-reads its title, thumbnail and file --
        when something about it changed on this side. Returns whether a client was reached."""
        return self.send_command("refresh_media", {"media": media})

    def send_focus_tab(self):
        """Asks the Stash Focus browser extension, through whichever Stash tab receives this, to bring
        the window and tab that last received open_media to the front. Returns whether a client was reached."""
        return self.send_command("focus_tab", {})

    def send_open_media(self, media, timestamp=None, playlist=None):
        """Tells Stash to open its page for media, the description the plugin built of the file in the viewer,
        at timestamp seconds into it when the viewer is showing a video part-way through. ``playlist`` is
        the queue to send with it (the viewer's playlist, or the browse view's marked items) when the user
        is playing from one or has several marked: {"items": [media, ...], "current": index or None}."""
        params = {"media": media, "suggested_path": media.get("suggested_path"), "timestamp": timestamp}
        if playlist is not None:
            params["playlist"] = playlist
        return self.send_command("open_media", params)

    def broadcast(self, message):
        with self.lock:
            connections = list(self.connections)
        reached = 0
        for connection in connections:
            if connection.send(message):
                reached += 1
        return reached

    def client_count(self):
        with self.lock:
            return len(self.connections)

    def accept_loop(self):
        while not self.stopped:
            try:
                sock, address = self.listener.accept()
            except socket.timeout:
                continue
            except OSError:
                break
            threading.Thread(target=self.serve, args=(sock, address), daemon=True).start()
        try:
            self.listener.close()
        except Exception:
            pass

    def heartbeat_loop(self):
        while not self.stopped:
            slept = 0.0
            while not self.stopped and slept < 5:
                time.sleep(0.2)
                slept += 0.2
            now = time.monotonic()
            with self.lock:
                connections = list(self.connections)
            for connection in connections:
                if connection.closed:
                    continue
                if now - connection.last_seen > SILENT_FOR:
                    rsimgv.host.log("warning", "Stash websocket: went silent; closing")
                    connection.close(1001, "no word for a while")
                elif now - connection.last_ping >= PING_EVERY:
                    connection.last_ping = now
                    try:
                        connection.frame(9, b"rsimgv")
                    except Exception:
                        connection.close(1001, "send failed")

    def serve(self, sock, address):
        connection = None
        try:
            sock.settimeout(None)
            buffered = Buffered(sock)
            if not self.handshake(sock, buffered):
                return
            connection = Connection(self, sock, address)
            connection.buffered = buffered
            with self.lock:
                self.connections.append(connection)
            rsimgv.host.log("info", "Stash websocket: Stash connected from " + str(address[0]))
            connection.send(self.hello(connection))
            while not self.stopped and not connection.closed:
                try:
                    text = connection.read_message()
                except (ConnectionError, OSError):
                    break
                if text is None:
                    break
                self.handle(connection, text)
        except Exception as exc:
            rsimgv.host.log("warning", "Stash websocket: " + str(address[0]) + ": " + str(exc))
        finally:
            if connection is not None:
                connection.close(1001, "")
                with self.lock:
                    if connection in self.connections:
                        self.connections.remove(connection)
                name = connection.client.get("name") or "Stash"
                rsimgv.host.log("info", "Stash websocket: " + str(name) + " disconnected")
            try:
                sock.close()
            except Exception:
                pass

    def handshake(self, sock, buffered):
        """Answers one WebSocket handshake, or refuses it in an HTTP answer the client can read before the socket closes."""
        def refuse(status, why):
            try:
                sock.sendall(("HTTP/1.1 " + status + "\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").encode())
            except Exception:
                pass
            rsimgv.host.log("warning", "Stash websocket: refused: " + why)
            return False

        try:
            head = buffered.until(b"\r\n\r\n", MAX_HEADER).decode("iso-8859-1")
        except Exception as exc:
            return refuse("400 Bad Request", str(exc))
        lines = head.split("\r\n")
        parts = lines[0].split()
        if len(parts) < 3 or parts[0] != "GET":
            return refuse("405 Method Not Allowed", "the handshake is a GET")
        target = parts[1]
        path, _, query = target.partition("?")
        if path not in PATHS:
            return refuse("404 Not Found", "nothing at " + path)
        headers = {}
        for line in lines[1:]:
            if ":" in line:
                name, value = line.split(":", 1)
                name = name.strip().lower()
                headers[name] = headers[name] + ", " + value.strip() if name in headers else value.strip()
        if "websocket" not in headers.get("upgrade", "").lower():
            return refuse("400 Bad Request", "not a websocket upgrade")
        if "upgrade" not in headers.get("connection", "").lower():
            return refuse("400 Bad Request", "the connection does not upgrade")
        key = headers.get("sec-websocket-key", "")
        if not key:
            return refuse("400 Bad Request", "no Sec-WebSocket-Key")
        if headers.get("sec-websocket-version", "13") != "13":
            return refuse("400 Bad Request", "only websocket version 13 is spoken")
        if is_loopback(self.bind):
            host = host_of(headers.get("host"))
            if host not in LOOPBACK and not is_loopback(host):
                return refuse("403 Forbidden", "the Host is not this machine")
            origin = headers.get("origin")
            if origin:
                origin_host = host_of(origin)
                if origin_host not in LOOPBACK and not is_loopback(origin_host):
                    return refuse("403 Forbidden", "the Origin is not this machine")
        if self.token:
            given = headers.get("x-rsimgv-token", "")
            authorization = headers.get("authorization", "")
            if authorization.lower().startswith("bearer "):
                given = authorization[7:].strip()
            if not given:
                given = urllib.parse.parse_qs(query).get("token", [""])[0]
            if not hmac.compare_digest(given, self.token):
                return refuse("401 Unauthorized", "the token does not match")
        accept = base64.b64encode(hashlib.sha1((key + GUID).encode()).digest()).decode()
        offered = [item.strip() for item in headers.get("sec-websocket-protocol", "").split(",")]
        out = [
            "HTTP/1.1 101 Switching Protocols",
            "Upgrade: websocket",
            "Connection: Upgrade",
            "Sec-WebSocket-Accept: " + accept,
        ]
        if SUBPROTOCOL in offered:
            out.append("Sec-WebSocket-Protocol: " + SUBPROTOCOL)
        try:
            sock.sendall(("\r\n".join(out) + "\r\n\r\n").encode())
        except Exception:
            return False
        return True

    def hello(self, connection):
        return {
            "type": "hello",
            "protocol": PROTOCOL,
            "id": connection.id,
            "time": time.time(),
            "server": {
                "name": "rsimgv",
                "plugin": "au.topher.stash",
                "version": getattr(rsimgv, "__version__", ""),
                "stash_url": self.stash_url,
                "address": self.address,
            },
            "capabilities": ["rpc", "mcp", "notifications", "commands", "ping"],
            "current_media": self.current,
        }

    def handle(self, connection, text):
        try:
            message = json.loads(text)
        except ValueError:
            connection.send(self.failure(None, None, "invalid_json", "not JSON"))
            return
        if not isinstance(message, dict):
            connection.send(self.failure(None, None, "invalid_request", "a message is a JSON object"))
            return
        if "jsonrpc" in message:
            threading.Thread(target=self.bare_mcp, args=(connection, message), daemon=True).start()
            return
        kind = message.get("type")
        if kind == "hello":
            self.hello_from(connection, message)
        elif kind == "ping":
            connection.send({"type": "pong", "id": message.get("id"), "time": message.get("time", time.time())})
        elif kind == "request":
            threading.Thread(target=self.request, args=(connection, message), daemon=True).start()
        elif kind == "response":
            self.response_from(connection, message)
        elif kind == "notification":
            if message.get("event") == "visibility":
                # Which Stash tab is on screen, as that changes: keeps pick_target current.
                data = message.get("data")
                visible = bool(isinstance(data, dict) and data.get("visible"))
                connection.visible = visible
                if visible:
                    connection.seen_visible = time.monotonic()
            else:
                rsimgv.host.log("info", "Stash websocket: " + str(message.get("event")) + ": " + str(message.get("data")))
        elif kind == "command":
            threading.Thread(target=self.inbound_command, args=(connection, message), daemon=True).start()
        elif "method" in message and "id" in message:
            threading.Thread(target=self.bare_rpc, args=(connection, message), daemon=True).start()
        else:
            ident = message.get("id")
            connection.send(self.failure(ident, kind if isinstance(kind, str) else None,
                                          "invalid_request", "a message names its type: hello, ping, request, response or notification"))

    def hello_from(self, connection, message):
        protocol = message.get("protocol", PROTOCOL)
        if protocol != PROTOCOL:
            rsimgv.host.log("warning", "Stash websocket: Stash speaks protocol " + str(protocol) + ", rsimgv speaks " + str(PROTOCOL))
            connection.close(1002, "unsupported protocol " + str(protocol))
            return
        client = message.get("client")
        connection.client = client if isinstance(client, dict) else {"name": message.get("name", "Stash")}
        if isinstance(client, dict) and client.get("visible"):
            connection.visible = True
            connection.seen_visible = time.monotonic()
        if message.get("name") and "name" not in connection.client:
            connection.client["name"] = message.get("name")
        connection.send({
            "type": "hello_ack",
            "protocol": PROTOCOL,
            "id": connection.id,
            "client": connection.client,
            "server": self.hello(connection)["server"],
        })

    def response_from(self, connection, message):
        ident = message.get("id")
        if message.get("error") is not None:
            rsimgv.host.log("warning", "Stash websocket: Stash could not do " + str(ident) + ": " + str(message.get("error")))
        else:
            rsimgv.host.log("info", "Stash websocket: Stash answered " + str(ident) + ": " + str(message.get("result")))

    def failure(self, ident, kind, code, text):
        return {"type": "response", "id": ident, "kind": kind, "error": {"code": code, "message": text}}

    def inbound_command(self, connection, message):
        """Runs a command Stash sent -- open_media today -- through the plugin's handler, and answers it on this
        connection only. The handler runs here, on a connection thread, so it may ask the server (GraphQL) but
        must hop to the main thread for anything of rsimgv's, as run_on_main and run_on_main_async do."""
        ident = message.get("id")
        command = message.get("command")
        params = message.get("params")
        if ident is None:
            connection.send(self.failure(None, "command", "invalid_request", "a command has an id, a command and params"))
            return
        if self.on_command is None or not isinstance(command, str) or not command:
            connection.send(self.failure(ident, "command", "unsupported_command", "rsimgv does not take commands"))
            return
        if params is None:
            params = {}
        if not isinstance(params, dict):
            connection.send(self.failure(ident, "command", "invalid_params", "params is an object"))
            return
        try:
            result = self.on_command(command, params)
        except CommandError as exc:
            connection.send(self.failure(ident, "command", exc.code, exc.message))
            return
        except TimeoutError:
            connection.send(self.failure(ident, "command", "timeout", str(command) + " took too long"))
            return
        except Exception as exc:
            connection.send(self.failure(ident, "command", "host_error", str(exc)))
            return
        connection.send({"type": "response", "id": ident, "kind": "command", "result": result})

    def request(self, connection, message):
        ident = message.get("id")
        kind = message.get("kind") or "rpc"
        method = message.get("method")
        params = message.get("params")
        if params is None:
            params = {}
        if ident is None and kind == "mcp":
            self.forward_mcp({"jsonrpc": "2.0", "method": method, "params": params})
            return
        if ident is None or not isinstance(method, str) or not method:
            connection.send(self.failure(ident, kind if isinstance(kind, str) else None,
                                          "invalid_request", "a request has an id, a method and params"))
            return
        if kind == "rpc":
            if not isinstance(params, dict):
                connection.send(self.failure(ident, kind, "invalid_params", "params is an object"))
                return
            try:
                result = self.call_on_main(method, params)
            except TimeoutError:
                connection.send(self.failure(ident, kind, "timeout", method + " took too long"))
                return
            except Exception as exc:
                connection.send(self.failure(ident, kind, "host_error", str(exc)))
                return
            connection.send({"type": "response", "id": ident, "kind": kind, "result": result})
        elif kind == "mcp":
            if not isinstance(params, dict):
                connection.send(self.failure(ident, kind, "invalid_params", "params is an object"))
                return
            inner = {"jsonrpc": "2.0", "id": ident, "method": method, "params": params}
            try:
                answer = self.forward_mcp(inner)
            except McpUnavailable as exc:
                connection.send(self.failure(ident, kind, "mcp_unavailable", str(exc)))
                return
            if answer is None:
                return
            if isinstance(answer, dict) and "error" in answer:
                error = answer.get("error") or {}
                message_text = str(error.get("message") or error) if isinstance(error, dict) else str(error)
                connection.send({"type": "response", "id": ident, "kind": kind,
                                 "error": {"code": "mcp_error", "message": message_text,
                                           "mcp_code": error.get("code") if isinstance(error, dict) else None}})
            else:
                result = answer.get("result") if isinstance(answer, dict) else answer
                connection.send({"type": "response", "id": ident, "kind": kind, "result": result})
        else:
            connection.send(self.failure(ident, kind if isinstance(kind, str) else None,
                                          "invalid_request", "a request is an rpc or an mcp request, not " + repr(kind)))

    def bare_rpc(self, connection, message):
        ident = message.get("id")
        method = message.get("method")
        params = message.get("params") or {}
        try:
            result = self.call_on_main(method, params if isinstance(params, dict) else {})
        except TimeoutError:
            connection.send({"id": ident, "error": {"code": "timeout", "message": str(method) + " took too long"}})
            return
        except Exception as exc:
            connection.send({"id": ident, "error": {"code": "host_error", "message": str(exc)}})
            return
        connection.send({"id": ident, "result": result})

    def bare_mcp(self, connection, message):
        try:
            answer = self.forward_mcp(message)
        except McpUnavailable:
            ident = message.get("id")
            if ident is not None:
                connection.send({"jsonrpc": "2.0", "id": ident,
                                 "error": {"code": -32603, "message": "the MCP server is not reachable"}})
            return
        if answer is not None:
            connection.send(answer)

    def call_on_main(self, method, params):
        """Runs a host method on the GTK main thread, as host.call insists, and waits for its answer."""
        return self.run_on_main(lambda: rsimgv.host.call(method, params))

    def run_on_main(self, fn, timeout=CALL_TIMEOUT):
        """Runs ``fn`` on the GTK main thread and waits for what it returns (or the exception it raises).

        The idle callback queued from this thread runs without a plugin context, which is enough for host
        calls: they need the main thread and the window, not a context. The answer is held in a slot only
        this call fills, so a second Stash, or the plugin being reloaded, cannot lose it.
        """
        return self._wait_on_main(lambda finish: finish(fn()), timeout)

    def run_on_main_async(self, starter, timeout=CALL_TIMEOUT):
        """Runs ``starter(finish)`` on the GTK main thread, for work that completes over several main-loop
        turns (retrying an open while a folder lists, say): starter calls ``finish(result)`` when done, from
        whatever later turn that happens on, and this waits for it here. A starter that raises before
        finishing answers with its exception."""
        return self._wait_on_main(starter, timeout)

    def _wait_on_main(self, starter, timeout):
        if self.stopped:
            raise RuntimeError("the Stash plugin is stopped")
        done = threading.Event()
        answer = {}

        def finish(result):
            if not done.is_set():
                answer["result"] = result
                done.set()

        def run():
            if self.stopped:
                answer.setdefault("error", "the Stash plugin stopped")
                done.set()
                return
            try:
                starter(finish)
            except Exception as exc:
                if not done.is_set():
                    answer["error"] = str(exc)
                    done.set()

        self.waiters[id(done)] = (done, answer)
        try:
            rsimgv.ui.idle_add(run)
        except Exception:
            self.waiters.pop(id(done), None)
            raise
        try:
            if not done.wait(timeout):
                raise TimeoutError("the main thread did not answer")
        finally:
            self.waiters.pop(id(done), None)
        if "error" in answer:
            raise RuntimeError(answer["error"])
        return answer.get("result")

    def forward_mcp(self, message):
        """Hands one MCP JSON-RPC message to rsimgv's built-in MCP server over HTTP, and gives its answer, or None
        for a notification: the tools, switches and exclusions are that server's, so they are not rebuilt here."""
        body = json.dumps(message).encode()
        headers = {"Content-Type": "application/json", "Accept": "application/json, text/event-stream"}
        if self.mcp_token:
            headers["Authorization"] = "Bearer " + self.mcp_token
        request = urllib.request.Request(self.mcp_url, data=body, headers=headers, method="POST")
        try:
            with urllib.request.urlopen(request, timeout=CALL_TIMEOUT) as response:
                text = response.read().decode("utf-8", "replace")
        except urllib.error.HTTPError as exc:
            try:
                text = exc.read().decode("utf-8", "replace")
            except Exception:
                text = ""
            if not text:
                raise McpUnavailable("the MCP server at " + self.mcp_url + " answered " + str(exc.code) + "; is it enabled (Preferences, Integration, MCP server)?") from None
        except (urllib.error.URLError, TimeoutError, OSError) as exc:
            raise McpUnavailable("cannot reach the MCP server at " + self.mcp_url + " (" + str(exc) + "); enable it under Preferences, Integration, MCP server") from None
        if not text.strip():
            return None
        if "data:" in text:
            for line in text.splitlines():
                if line.startswith("data:") and line[5:].strip() not in ("", "[DONE]"):
                    text = line[5:].strip()
                    break
        try:
            return json.loads(text)
        except ValueError:
            raise McpUnavailable("the MCP server at " + self.mcp_url + " answered something that is not JSON") from None