# SVP Manager Socket

Emulates the SVP manager's Unix socket (`/tmp/com.svpteam.svp` by default) so SVP's flow library and control
plugin can finish their handshake without the SVP manager running.

- Handshakes (client types 0 and 3) are answered with a type 4 reply carrying `process_id XOR 0x329120`.
  Only SVP protocol version 2 is accepted for type 0.
- Per-frame reports (types 1 and 5) get "no change" replies; ambient light data (type 20) is ignored.
- A stale socket file is removed at start. If another program is listening on the path, the plugin reports it
  and does not start.

The protocol comes from reverse-engineered notes and was ported from `svp-mpv-controller`'s `svp_manager.py`.
It has not been checked against a real SVP client. Enable the plugin on **Preferences → Integration → Plugins**.
