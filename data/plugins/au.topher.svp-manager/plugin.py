"""SVP Manager Socket: emulate the SVP manager's Unix socket.

SVP's client components connect to ``/tmp/com.svpteam.svp`` and exchange framed
binary messages. Each message is a 7-byte header followed by parameters and a
payload::

    byte    0      magic, always 1
    byte    1      message type
    byte    2      number of int32 parameters (n)
    int32   3..6   payload length, little-endian
    int32[n]       parameters, little-endian
    bytes          payload

Handshakes (client types 0 and 3) get a type 4 reply carrying the token
``process_id XOR 0x329120``. Only SVP protocol version 2 is accepted for type 0.
Per-frame reports (types 1 and 5) get "no change" replies. The protocol follows
reverse-engineered notes and has not been checked against every SVP client.

Clients are served on worker threads. The plugin never calls the host, so
nothing here touches the GTK main thread.
"""

import json
import os
import socket
import socketserver
import struct
import threading

import rsimgv

MAGIC = 1
HEADER = struct.Struct("<BBBi")
SUPPORTED_VERSION = 2
HANDSHAKE_KEY = 0x329120
READ_CHUNK = 65536
NO_CHANGE = -1000

# Client -> manager.
HANDSHAKE = 0
FRAME_STAT = 1
PLUGIN_HANDSHAKE = 3
FRAME_ACK = 5
LIGHT_DATA = 20

# Manager -> client.
RATE_OVERRIDE = 1
HANDSHAKE_REPLY = 4
FLAG = 5

DEFAULTS = {"socket_path": "/tmp/com.svpteam.svp"}


def encode_reply(message_type, params, payload=b""):
    body = struct.pack(f"<{len(params)}i", *params) if params else b""
    return HEADER.pack(MAGIC, message_type, len(params), len(payload)) + body + payload


def parse_stream(buffer):
    """Return (messages, remainder, desynced) for the complete messages in ``buffer``.

    A message is (type, params, payload). A bad magic byte or a negative count or
    length means the stream cannot be recovered, so ``desynced`` is true.
    """
    messages = []
    offset = 0
    while len(buffer) - offset >= HEADER.size:
        magic, message_type, n_params, payload_len = HEADER.unpack_from(buffer, offset)
        if magic != MAGIC or payload_len < 0 or n_params < 0:
            return messages, b"", True
        total = HEADER.size + 4 * n_params + payload_len
        if len(buffer) - offset < total:
            break
        params_at = offset + HEADER.size
        params = list(struct.unpack_from(f"<{n_params}i", buffer, params_at))
        payload = bytes(buffer[params_at + 4 * n_params: offset + total])
        messages.append((message_type, params, payload))
        offset += total
    return messages, bytes(buffer[offset:]), False


def handle_message(message_type, params):
    """Return the reply bytes for a message, or None when no reply is due."""
    if message_type == HANDSHAKE:
        if len(params) != 2:
            rsimgv.host.log("error", f"SVP handshake expects 2 parameters, got {len(params)}")
            return None
        version, process_id = params
        if version != SUPPORTED_VERSION:
            rsimgv.host.log("error", f"Unsupported SVP version {version}")
            return None
        rsimgv.host.log("info", f"SVP handshake accepted for process {process_id}")
        return encode_reply(HANDSHAKE_REPLY, [process_id ^ HANDSHAKE_KEY])
    if message_type == PLUGIN_HANDSHAKE:
        if len(params) != 1:
            rsimgv.host.log("error", f"SVP plugin handshake expects 1 parameter, got {len(params)}")
            return None
        rsimgv.host.log("info", f"SVP control plugin connected for process {params[0]}")
        return encode_reply(HANDSHAKE_REPLY, [params[0] ^ HANDSHAKE_KEY])
    if message_type == FRAME_STAT:
        return encode_reply(RATE_OVERRIDE, [NO_CHANGE, NO_CHANGE])
    if message_type == FRAME_ACK:
        return encode_reply(FLAG, [NO_CHANGE])
    # LIGHT_DATA and unknown types get no reply.
    return None


class _Handler(socketserver.BaseRequestHandler):
    def handle(self):
        buffer = b""
        try:
            while True:
                data = self.request.recv(READ_CHUNK)
                if not data:
                    return
                messages, buffer, desynced = parse_stream(buffer + data)
                for message_type, params, _payload in messages:
                    reply = handle_message(message_type, params)
                    if reply is not None:
                        self.request.sendall(reply)
                if desynced:
                    rsimgv.host.log("warning", "SVP stream desynced; closing client")
                    return
        except OSError:
            # The client went away, or the server closed the connection on shutdown.
            return


class _Server(socketserver.ThreadingMixIn, socketserver.UnixStreamServer):
    daemon_threads = True


class Plugin:
    def __init__(self):
        self._server = None
        self._path = None

    def activate(self, host):
        path = self._load_config()["socket_path"]
        # A socket file left by a previous run would make bind() fail. Only a socket is removed.
        try:
            if os.path.exists(path):
                probe = socket.socket(socket.AF_UNIX)
                try:
                    probe.connect(path)
                except OSError:
                    os.unlink(path)  # stale: nobody is listening
                else:
                    rsimgv.notify(f"SVP Manager: {path} is in use by another program.", level="warning", seconds=8)
                    return
                finally:
                    probe.close()
            self._server = _Server(path, _Handler)
        except OSError as exc:
            rsimgv.notify(f"SVP Manager: cannot listen on {path}: {exc}", level="error", seconds=8)
            return
        self._path = path
        threading.Thread(target=self._server.serve_forever, name="svp-manager", daemon=True).start()
        rsimgv.host.log("info", f"SVP manager listening on {path}")

    def deactivate(self):
        server, self._server = self._server, None
        if server is not None:
            threading.Thread(target=server.shutdown, daemon=True).start()
            server.server_close()
        if self._path is not None:
            try:
                os.unlink(self._path)
            except FileNotFoundError:
                pass
            self._path = None

    def _load_config(self):
        config = dict(DEFAULTS)
        path = os.path.join(os.path.dirname(rsimgv.host.config_path()), "config.json")
        try:
            with open(path, "r", encoding="utf-8") as file:
                loaded = json.load(file)
            if isinstance(loaded, dict) and isinstance(loaded.get("socket_path"), str) and loaded["socket_path"].strip():
                config["socket_path"] = loaded["socket_path"].strip()
        except FileNotFoundError:
            pass
        except Exception as exc:
            rsimgv.notify(f"SVP Manager: cannot read {path}: {exc}", level="warning", seconds=8)
        return config
