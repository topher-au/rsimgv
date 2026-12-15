# rsimgv — implementation plan to resolve all DS41 + Ember audit findings

- **Date:** 2026-12-15
- **Inputs:** `/home/user/Projects/rsimgv-ds41.md` (30 findings),
  `/home/user/Projects/rsimgv-ember.md` (H1–H5, M1–M10, §4.1–39, §5 suspicions),
  synthesised in `/home/user/Projects/rsimgv-ember-compare.md` (B1–B19 shared
  themes, DS41-only and Ember-only items, divergences §4).
- **Codebase baseline (verified 2026-12-15):** repo at commit `a2fea9f`
  ("Merge branch 'feat/controls-seek-and-template-vars'") on `main` — exactly
  Ember's audited commit. Working tree clean except pre-existing
  `third_party/open-svpflow` submodule dirt, which must be left untouched
  throughout. 113 Rust files under `src/` (`fs/`, `keybindings/`, `media/`,
  `mpv/`, `overlay/`, `playlist/`, `plugins/`, `search/`, `services/`,
  `settings/`, `storage/`, `ui/`, `vfs/`), C backend in `native/backend.c` +
  `native/pygobject_bridge.c`, Meson-first build (`meson.build`, `dev.sh`),
  Cargo package `rsimgv 0.1.2`, inline test modules throughout (~419 tests).
- **Status of this document:** plan only. No code has been changed, no branch
  created, nothing committed. §0 step 0.1 is where branching starts when
  implementation is authorised.

> **Implementation status (added 2026-12-16):** implementation authorised and
> started on branch `fix/audit-remediation` (single branch, one commit per
> plan step — the Phase 0.1 alternative). Note the codebase has drifted since
> the audited baseline `a2fea9f`: the branch starts at `bca2b76` (~48 commits
> later, playlist-favourite/stash work), so plan line numbers must be
> re-verified against current code before each step. **Decisions:** D1 settled
> with the user as recommended (generated `0600` secret file in config dir +
> `RSIMGV_IPC_TOKEN` env override; token required on TCP/HTTP/line incl.
> loopback; Unix socket `0600` + peer-uid check). All other decisions
> (D2–D10) proceed on the plan's default recommendations as working
> assumptions, to be confirmed at their phase gates. Scope for the first
> implementation session: Phases 0→2, then subsequent phases as far as safely
> possible. Standing instructions reaffirmed: never `cargo check` (use
> `cargo build` via Meson/`dev.sh cargo`); do not run the unit-test suite
> unless explicitly authorised.
>
> **Progress after the first implementation session (2026-12-16):** DONE —
> Phase 0 (branch/plan/baseline), Phase 1 (IPC token, unix-socket safety,
> `remote.*` exclusion, plugin-config containment, bounds, stop-cuts-calls,
> timeout cancellation, clients/docs), Phase 2 (crash handlers, SVP clamp,
> screenshot panic, CLI `-`, set-once locale), Phase 3 (window/preferences
> handler lifetimes + singleton dialog, overlay-editor weak captures with
> dialog-held ownership, watcher-list pruning, ItemGrid ids, sibling
> downgrades), Phase 4 (FileStore Reading lifecycle), Phase 5 (viewer
> release ordering, crop lifecycle + key block, prepared/decode guards,
> delayed-load commit, folder-step generation), Phase 8 steps 8.1
> (atomic writes + 0600 config callers), 8.5, 8.7, 8.9, 8.10, Phase 9 steps
> 9.3, 9.5, 9.6 (failure-set bound; channel bound skipped with rationale in
> the commit), 9.7, 9.8, 9.9, Phase 10 steps 10.1–10.9, Phase 11 (incl. 11.4
> render-gate generation and the 6.5 stop-before-replace guard), Phase 12
> (12.1 pkg-config checks, 12.2 plain-`cargo build` fallback verified).
> NOT DONE (XL, need dedicated sessions + runtime verification): Phase 6
> (6.1/6.2 multi-window mpv slots, 6.3 mpv.conf fan-out, 6.4 socket inode —
> 6.5 done via 11.5), Phase 7 (plugin context/generations/reload/VFS),
> Phase 8 steps 8.2 (flock), 8.3 (merge honesty, needs D5 confirmation),
> 8.4 (parent-dir watcher), 8.6 (shared SQLite handle), 8.8 (IPC batch
> atomicity), Phase 9 steps 9.1 (remote offload), 9.2 (upscaled hashing),
> 9.4 (blocking-read cancellables). Phase 13 verdicts are recorded inline
> in the step commits above; Phase 14 sweep remains. Verification so far:
> Meson baseline build, repeated `./dev.sh cargo build`, one plain
> `cargo build` (12.2); unit-test suite NOT run (standing instruction).
>
> **Progress after the second implementation session (2026-12-16):** DONE —
> the load-time hang fix (Phase 4.3's queued `start_check` callbacks multiplied
> whole-tree restyles; deduped at the `expandable_of` call site, OS name cached;
> verified by isolated-config repro: main thread idles, no spin), a
> preferences-open panic fix found in manual use (`RefCell` borrow in a match
> scrutinee living across its arms; hoisted, other scrutinee sites audited,
> verified by activating the `preferences` action over D-Bus), Phase 6
> (6.1 window-keyed slots, 6.2 preview/held-click/thumbnail scoping, 6.3
> config fan-out, 6.4 socket inode guard; 6.5 verified present), Phase 7
> (7A.1–7A.7 context/generations/token `action_done`/reload/unload/manifest,
> 7B.1–7B.6 VFS robustness — compat shims keep bundled examples working
> unchanged), Phase 8 remainder (8.2 flock, 8.3 merge honesty incl. S2/S3 per
> D5 default, 8.4 parent-dir watcher, 8.6 single shared SQLite handle incl.
> `RemoteInfo`, 8.8 IPC batch atomicity, 10.7 leftover casts), Phase 9
> remainder (9.1 remote offload via `dispatch`, 9.2 upscaled LRU + async
> hashing, 9.4 cancellable chunked reads + generation-stamped RAII slots,
> 9.6 bounded listing channel, `read` 256 MiB cap, mpv reply-line cap), and
> the Phase 13 verdicts + Phase 14.1/14.2 sweep recorded below. Verification:
> repeated warning-free `./dev.sh cargo build` and Meson builds, hang repro
> re-run clean on the final tree, isolated two-window launch smoke. Unit-test
> suite NOT run (not authorised at the Phase 14 gate); manual GUI matrix
> (two-window playback independence, SVP on/off, GL rotation/teardown,
> plugin reload/disable with a GUI) NOT exercised — see Phase 14.3.

## How to use this plan

- Phases are ordered by risk and dependency, **not** by source-report
  numbering. Each numbered step lists: issue refs, files, concrete changes,
  acceptance criteria, effort (S = hours, M = 1–2 days, L = 3–5 days,
  XL = >5 days, one developer, indicative only), and dependencies.
- Every source finding maps to ≥1 step; Appendix A is the coverage matrix.
- Commits: one logical commit per numbered step (or per sub-bullet where
  noted), Conventional-Commit messages, staged-diff inspection before each
  commit, per the repo's `CLAUDE.md`. Suggested branch names are per-phase
  `fix/<phase>` branches off `main`, landed sequentially; never commit to
  `main`, never merge/push unless asked.
- Verification discipline (standing user instructions): **never run
  `cargo check`** (use `cargo build` via Meson/`dev.sh cargo`); **do not run
  the unit-test suite unless the user explicitly asks** — test steps below say
  "add test" (writing tests is fine) and "run if authorised" at phase gates.
  Building, type-checking via `cargo build`, and lint/format checks are fine.
- "Add test" below means add inline-module tests following the existing
  pattern (e.g. `storage/atomic_file.rs` tests, `settings/tests.rs`,
  `keybindings/table.rs` tests), plus the manual/runtime drivers in step 0.3.

## Decisions to settle before the phases that depend on them

| ID | Decision | Affects | Default recommendation in this plan |
|---|---|---|---|
| D1 | IPC credential design: token storage (generated secret file `0600` in config dir vs GSettings key vs env var), header/name for line protocol, `clients/python` compat, loopback included or not | Phase 1 | Generated secret file + `RSIMGV_IPC_TOKEN` env override; token required on TCP/HTTP incl. loopback; Unix socket gated by `0600` + peer-uid check |
| D2 | Per-window mpv architecture: per-viewer `Player` vs window-keyed slot map | Phase 6 | Window-keyed slot map (preserves viewer/preview sharing within a window, isolates windows) |
| D3 | Plugin `action_done` token API: explicit token parameter vs plugin+action-keyed pending map | Phase 7A | Token-keyed map keyed by `(plugin, generation, action)` with optional-token compat shim — final shape after inspecting `data/plugins/` usage (step 7A.3) |
| D4 | Direct `libc` dependency for `flock` + socket mode/umask control, or std-only emulations | Phases 1, 8 | Add `libc` (already transitive via gtk/glib stack; small, standard). Fallback if rejected: lockfile with stale-check, umask-around-bind |
| D5 | Settings watcher/writable/deleted-file semantics (Ember S1–S3): parent-dir monitor? writable restored on successful `refresh()`? deleted-file-on-disk behaviour | Phase 8 | Parent-dir monitor; writable restored when file parses again; missing file at `apply` time treated as empty **only if it was missing at startup**, else abort with error — confirm with user at Phase 8 |
| D6 | Shared SQLite handle threading: single `Arc<Mutex<MediaIndex>>` vs dedicated DB thread | Phase 8 | `Mutex` handle (rusqlite `Connection` is `Send`; current wrappers already serialise per-subsystem). Revisit only if contention shows in profiling |
| D7 | Favourite-hash format widening (E-§4.17) migration: dual-read old/new names | Phase 10 | Write new u64 names, resolve tries new then legacy u32 |
| D8 | `cargo build` fallback scope (E-§4.39): full gresource+SVP bundle generation in `build.rs`, or documented `dev.sh cargo` only | Phase 12 | Investigate bundle formats first (step 12.2); implement fallback only if replicable without new heavy dependencies |
| D9 | Crop-edit navigation UX: block stepping while editing vs implicitly cancel edit on navigation | Phase 5 | Cancel edit in `release()` **and** block state-changing actions while editing (both reports' suggestions combined) |
| D10 | Normalised plugin module naming (E-M8): encoding scheme for `-`/`.` in ids | Phase 7A | Unambiguous escaping (e.g. `-`→`_dash_`, `.`→`_dot_`); purge handles both old and new names during transition |

Effort total (indicative, single developer): **~85–140 working days** across
Phases 0–14, dominated by Phase 6 (multi-window mpv), Phase 7 (plugin
lifecycle), and Phase 8 (storage). Re-estimate XL items after Phase 0
reproduction. Many Low items are one-line fixes batched in Phase 10/12.

---

## Phase 0 — Baseline, branching, reproduction harness (no behaviour change)

**Goal:** a known-good starting point and cheap reproductions for the
runtime-only claims, before touching code.

- **0.1 Branching & tracking setup.** `git checkout -b fix/audit-remediation`
  from `main` at `a2fea9f` (or per-phase `fix/ipc-security`,
  `fix/settings-handlers`, … if parallelising — recommended: per-phase
  branches, sequential landing). Copy this plan into the repo as
  `docs/audit-fix-plan.md` (multi-quarter work justifies the tracking file per
  `CLAUDE.md` §11) and commit it as `docs: add audit remediation plan`.
  Confirm `third_party/open-svpflow` dirt stays out of every commit
  (stage filespecs, inspect staged diff each time).
  *Effort: S. Depends: user go-ahead.*
- **0.2 Baseline build.** Build via Meson (`meson setup builddir && meson
  compile -C builddir`) and record result/time. Note plain `cargo build`
  currently fails (E-§4.39) — that is expected pre-Phase-12, not a regression.
  Do **not** run `cargo check` (blocked) and do not run the test suite unless
  the user explicitly authorises it at this gate.
  *Acceptance:* clean Meson build at `a2fea9f` recorded. *Effort: S.*
- **0.3 Reproduction drivers (throwaway, under `/tmp/opencode/`; not committed).**
  1. *Leak driver:* scripted open/close of windows + preferences dialogs +
     folder reloads, sampling RSS and `GObject` counts (e.g. via
     `gdbus`/test hooks or `/proc` + repeated weakref probes in a debug
     build) — targets B2/B3/B5/H3/H4.
  2. *Multi-window driver:* two windows, play video in both, observe frame
     theft (DS2); `mpv.conf` touch reloads only last window (E-§4.10).
  3. *Folder-watch driver:* remove the currently shown file from its folder
     while playing (DS3) and while a picture decode is in flight (E-§4.1).
  4. *IPC negative probes:* python socket client attempting (a) loopback TCP
     method call with no credentials, (b) `settings.set remote.socket.path`
     → regular file → enable socket, (c) `plugins.set-setting` with
     `id="../../tmp/x"`, (d) 5 MiB single line, (e) slow-loris connection then
     disable external access (H1/H2/H5 — expect all to succeed pre-fix).
  5. *Crop driver:* open crop editor, step to next video, Apply — check which
     file the crop lock lands on (B4).
  *Acceptance:* each driver produces a pass/fail observation recorded against
  the issue ID; drivers reused as acceptance checks in later phases.
  *Effort: M. Depends: 0.2.*
- **0.4 Settle D1–D10** (§Decisions) with the user; record choices in the
  in-repo plan copy. *Effort: S (mostly decision time).*

**Phase gate:** baseline build green; drivers 0.3.1–0.3.5 recorded;
decisions D1–D10 answered. Commit: `docs: record audit reproduction baseline`.

---

## Phase 1 — IPC security hardening (H1, H2, H5, B12, B13, DS14/D14a)

Branch: `fix/ipc-security`. Files: `src/services/ipc.rs`, `src/services/remote.rs`,
`src/main.rs` (config reapply ~182–187, call poller ~350), `src/plugins/mod.rs`
(`set_plugin_setting:796`, `plugin_config:780`, `config_dir:758`),
`src/plugins/manifest.rs` (`valid_id:310`), `data/au.topher.rsimgv.gschema.xml`
(remote schemas ~1030–1070), `clients/python/` (client token support).

- **1.1 Credential plumbing (D1).** Add token source: env `RSIMGV_IPC_TOKEN`
  wins; else generate+persist `0600` secret file under the config dir on first
  external-enable. Thread `Option<String>` token into `Server::apply`.
  TCP/HTTP handlers require it (`Authorization: Bearer …` for HTTP; framed
  first message or header line for the line protocol — pick one, implement in
  `serve_lines`/`serve_http_request`/`answer` path, constant-time compare).
  Unix socket: keep `0600`, add peer-uid check where the platform exposes
  credentials (`SO_PEERCRED` via libc per D4; otherwise rely on mode +
  directory privacy and document). Update `clients/python` to send the token.
  *Acceptance:* driver 0.3.4(a) rejected pre/post token; legitimate client
  with token works on TCP, HTTP, line, Unix. *Effort: M–L. Depends: D1, D4.*
- **1.2 `serve_unix` unlink safety (B13).** Before bind: `symlink_metadata`;
  if existing path is a socket owned by euid → unlink; if it is a regular
  file/dir/other → return error, never unlink. After bind record
  `(dev, ino)`; `Server::stop`/re-apply unlinks **only if** current
  `metadata` still matches the recorded inode (fixes DS14 stop-removal too).
  Create socket with tight mode: `umask(0o077)` around bind then restore
  (serialised by the existing server mutex), or libc bind with explicit mode
  (D4). *Acceptance:* driver 0.3.4(b) leaves victim file intact; stale socket
  from dead instance still recoverable. *Effort: M.*
- **1.3 Exclude `remote.*` from IPC settings writes (H1 chain break).** In
  `remote.rs` `settings.set`/`settings.update`/`settings.reset` handlers:
  reject any key under `remote.` (at minimum `remote.socket.path`,
  `remote.tcp.*`, `remote.http.*`, `remote.external-access`) with a clear
  error. Belt-and-braces: also apply the same exclusion in
  `Settings`-backend batch path if exposed. *Acceptance:* IPC attempt to set
  `remote.socket.path` fails; GUI preferences can still change it.
  *Effort: S.*
- **1.4 Plugin-config traversal containment (H2).** In `set_plugin_setting`
  and `plugin_config`: (i) `id` must satisfy `manifest::valid_id` **and**
  (when plugin discovery has run) match a discovered manifest id;
  (ii) canonicalise `config_dir(id)` and require it to stay under the plugins
  config base (`starts_with` check); (iii) `key` must be among the plugin's
  declared settings (from its manifest) — reject otherwise. Add unit tests
  with `../../tmp/x`, absolute paths, `a/b`, empty id, undeclared key.
  *Acceptance:* driver 0.3.4(c) rejected; legitimate set/get round-trips.
  *Effort: M. Depends: none (independent of 1.1, but land after it).*
- **1.5 Resource bounds (B12).** Constants: `MAX_LINE = 1 MiB` (align with
  existing 1 MiB HTTP body cap, `ipc.rs:32`), `MAX_HEADERS = 100`,
  `MAX_HEADER_BYTES = 64 KiB`. Replace unbounded `read_line` with
  capped reader (`Read::take(limit+1)` + length check → error response/close).
  Set read/write timeouts on all streams (e.g. 30 s idle). Bound concurrency:
  atomic counter, `MAX_CONNECTIONS = 64`; excess connections closed
  immediately. *Acceptance:* driver 0.3.4(d)(e) bounded; normal clients
  unaffected. *Effort: M.*
- **1.6 `stop()` cuts live connections (H5 part 3).** Track per-connection
  stream clones + thread handles in `Server`; `stop()` sets shutdown flag,
  `shutdown(Both)` on tracked streams, joins with timeout. `serve_lines`
  checks the flag between reads. *Acceptance:* open connection is served
  before disable, dead immediately after (driver 0.3.4e post-fix). *Effort: M.*
- **1.7 Stale timed-out calls never execute (D14a).** Add cancellation to
  `Call` (`Arc<AtomicBool>` or deadline); the GTK-side dispatcher checks it
  immediately before invoking the method and skips + logs if expired.
  `answer()` marks cancelled on timeout instead of abandoning silently.
  *Acceptance:* queue a side-effecting call behind a blocked main loop past
  timeout; confirm no execution after unblock. *Effort: M. Depends: 1.5.*
- **1.8 Docs/client parity.** Document token acquisition + transports in
  README/docs; update `clients/python` examples. Commit per step.

**Phase gate:** all 0.3.4 probes now fail closed; Meson build green.
Commits e.g. `fix(ipc): require token on TCP/HTTP transports`,
`fix(ipc): refuse to unlink non-socket paths`, `fix(plugins): contain plugin config ids`.

---

## Phase 2 — Quick wins (B1, M4, E-§4.6, D29, D27)

Branch: `fix/audit-quick-wins` (or fold 2.1 into Phase 1's branch — it is
independent; separate branch preferred for clean history).

- **2.1 Crash handlers (B1).** In `src/main.rs` (~80–110): delete the
  `SIGSEGV`/`SIGABRT` custom handlers (default disposition → core dumps work,
  no recursive abort). Keep the bare-atomic `SIGINT` handler. If backtraces
  on crash are deemed essential, alternative per both reports: single static
  `write(2)` message then `_exit(128+signum)` — decide at implementation;
  default is removal. *Acceptance:* `kill -SEGV` a test instance → terminates
  with signal status, no hang/recursion. *Effort: S.*
- **2.2 SVP fps clamp panic (M4).** `src/mpv/svp.rs:78`: normalise
  `(lo,hi) = (min.min(max), min.max(max))` before `clamp`; guard non-finite
  after the `i32`→`f64` conversion. Add unit test min>max. *Effort: S.*
- **2.3 Screenshot `DateTime` panic (E-§4.6).** `window.rs:3645`: match
  `now_local()` `None` → `notify_error`, no `expect`. Grep for sibling
  `expect("the local time")` sites. *Effort: S.*
- **2.4 CLI `-` filtering (D29).** `main.rs:252-257`: remove the
  `starts_with('-')` filter; rely on the parsed `arguments` (post-`--`
  positionals kept verbatim); unknown options surface the parser's error.
  Test `-photo.png` path reaching the opener. *Effort: S.*
- **2.5 Locale set-once (D27).** `src/mpv/mod.rs:426-432`: move
  `setlocale(LC_NUMERIC,"C")` to one synchronised startup site in `main`
  before worker threads spawn; delete from `Player::new`. *Effort: S.*

**Phase gate:** build green; each item individually observable. One commit
per item (`fix: …`).

---

## Phase 3 — Settings-handler lifetimes & watcher lists (B2, B3, B14, D4a, D11a, M2, E-§4.8/9/11/12)

Branch: `fix/settings-handlers`. Reuse existing in-tree patterns:
`Settings::connect_guarded`/`GuardHandle` and `ChangedHandler`+`disconnect`
(`src/settings/tree.rs:196-289`, verified), the `action_guards` disconnect in
`Window::connect_destroy` (`window.rs:278-290`), and the prune-on-notify
pattern in `src/ui/menus.rs:53-64`.

- **3.1 Inventory.** Grep every `connect_changed` / `connect_guarded` /
  `connect_*_notify` call in `window.rs`, `preferences.rs`, `media_viewer.rs`,
  `browse_view.rs`, `thumbnail_bar.rs`, `fs_tree.rs`, `item_grid.rs`,
  `overlay_editor.rs`; tabulate (site, capture strength, id stored?,
  disconnect site?) in the plan copy. This list drives 3.2–3.6 and the final
  Phase 14 re-grep.
- **3.2 Window (`src/ui/window.rs`).** (i) `browse.show-hidden` handler
  (~321–334): capture `tree.downgrade()` (weak) instead of `tree.clone()`;
  upgrade-guard inside. (ii) Store **all** handler handles created in
  `Window::new` — the 64 `VIEWER_SETTINGS` handlers (~424–433), the extras at
  ~322/332/342/396/407/415/437/489/492, per-tab handlers (~4589) — in `imp`
  (`Vec<ChangedHandler>`/`Vec<GuardHandle>`), disconnect every one in
  `connect_destroy` alongside `action_guards`. (iii) Switch
  `add_sort_action` (~4877) from `connect_changed` to `connect_guarded` to
  match `add_show_directories_action` (~4901). (iv) Surface handlers
  (~243–259, E-§4.8): store `(surface, handler-id)` pair; on re-realize with a
  new surface, disconnect previous pair first.
  *Acceptance:* leak driver 0.3.1 window-cycle stable; settings write after
  window close touches no dead widget (assert via debug counter/log in
  driver). *Effort: M.*
- **3.3 Preferences (`src/ui/preferences.rs`).** Store ids of the manual
  handlers at ~547–551, ~581, ~2007–2012 in the dialog's imp; disconnect all in
  `connect_closed` with the three already-handled ids (~637–658); delete the
  dead `Rc<RefCell<Option<…>>>` construction (~646–647). Singleton-guard
  `present_preferences` (`window.rs:4727-4735`): keep a `WeakRef` to the open
  dialog on the window; present existing (raise) instead of constructing a
  new one per activation. *Acceptance:* 20× open/close preferences → row
  widget count stable in driver. *Effort: M.*
- **3.4 Overlay editor cycle (D4a).** `src/ui/overlay_editor.rs:83-122`:
  button closures capture `Weak<Editor>` (`Rc::downgrade`) and early-return on
  failed upgrade; ensure the `settings.connect_changed("viewer.overlay-layout")`
  watcher holds only a weak ref and its handler id is disconnected when the
  editor is dropped/closed. *Acceptance:* open/close editor N×, change layout
  setting, only live editors react. *Effort: S–M.*
- **3.5 Watcher-list subscription API (B14, D11a).** For each global vec —
  `media_overlay::WATCHERS` (`media_overlay.rs:254`), thumbnail
  `aggression_watchers` (`thumbnail.rs:366`), `browse_view.rs:1384`,
  `thumbnail_bar.rs:256`, `media_viewer.rs:755`, `window.rs:518` — change
  registration to return a subscription id (or store weak refs only) and prune
  dead entries on every notify (the `menus.rs:60-64` retain pattern);
  additionally implement `menus::track` pruning (E-§4.11). Where widgets own
  the registration, unregister in widget `dispose`. Keep notify semantics
  identical for live watchers. *Acceptance:* construct/destroy 100 viewers;
  vec lengths bounded; preview change cost flat. *Effort: M.*
- **3.6 ItemGrid handler id (E-§4.9).** `item_grid.rs:1117-1119`: store the
  `page_size_notify` id next to the already-stored `value-changed` id
  (~1112–1115); disconnect both on adjustment replacement/dispose. *Effort: S.*
- **3.7 Suspected sibling cycles (E-§4.12).** Downgrade sibling captures in
  `crop_editor.rs:225-294, 341, 359`, `thumbnail_bar.rs:114-129` (wheel
  controller), `playlist_panel.rs:181-189, 991-1020`, `preferences.rs:844-864`,
  `window.rs:296-308`. Where a widget already has `dispose`, clear container
  children refs there (pattern per `overflow_box.rs:122-129` comment).
  *Acceptance:* driver shows no growth; behaviour unchanged (these are
  capture-only changes). *Effort: M.*

**Phase gate:** leak driver flat across window/preferences cycles. Commits
per file (`fix(ui): disconnect settings handlers on window destroy`, …).

---

## Phase 4 — FileStore reader lifecycle (B5/H4, D10a, E-§4.14, E-§4.15)

Branch: `fix/filestore-reading`. Files: `src/fs/store.rs` (Listing:62,
Reading:138, read:162–213, discard_idle:238, trim:569), `src/fs/node.rs`
(load:~322–339, start_check:100–113), `src/ui/browse_view.rs` (dispose),
`src/ui/fs_tree.rs:778` (sole `start_check` caller).

- **4.1 `Drop for Reading`.** Implement `Drop` calling the existing
  detach-by-id logic (cf. `store.rs:519` retain-by-id) — must be idempotent
  (`cancel()` twice = no-op), panic-safe (no unwinding allocation; use
  try-lock/`try_borrow` guards). Store the `Reading` handle in `FsNode`
  (new `RefCell<Option<Reading>>` field; replaced on re-load, taken on
  unload) instead of discarding it at `node.rs:339`.
- **4.2 Terminal-state reads don't register readers.** In `FileStore::read`
  (~193): only push to `listing.readers` when state is `Loading`; for
  `Loaded`/`Failed`, schedule the existing `on_done` delivery without
  registering. For `Failed`, first evict the failed listing (fresh retry) —
  transient errors must not pin forever (H4). Keep `finish()` drain
  semantics for `Loading` unchanged.
- **4.3 `start_check` callback contract (E-§4.14).** When result known →
  invoke `on_done` immediately; when a check is running → queue the callback
  (small `Vec` on the node) and invoke all on completion; never silently drop.
- **4.4 `clear_under` stale marking (E-§4.15).** In `store.rs:454-469`: for
  `Loading` listings under the cleared path, mark `stale` (or discard +
  cancel its reader) so the eventual `finish` cannot publish a populated-but-
  gone listing as current; mirror `settled()` (`:471-483`) logic.
- **4.5 `BrowseView` dispose cancellation (D10a).** Add `dispose` override in
  `browse_view.rs` (chaining to parent) that cancels `imp.reading`, drops the
  stored `Reading`, and disconnects its timers; verify against existing
  widget subclasses' dispose patterns in `src/ui/`.
- **Tests:** store-level — read a `Loaded` dir twice → `readers` empty, trim
  evicts; `Failed` → retry succeeds; drop `Reading` mid-load → reader
  detached, worker cancelled. *Acceptance:* driver 0.3.1 folder-reload cycles
  bounded; failed-then-mounted folder recovers without restart.
  *Effort: M. Depends: Phase 3 (dispose patterns) — soft.*

---

## Phase 5 — MediaViewer state & async-completion bundle (DS3, B4, DS13, DS23, E-§4.1, E-§4.2)

Branch: `fix/mediaviewer-state`. Files: `src/ui/media_viewer.rs`
(update_paths:~1171, load/release:~1201/3300/3618, finish_load:~3345,
prepare_watch:~2882, finish_crop_edit:~1334, prepared:~3473, decode:~3529/3571),
`src/ui/key_handler.rs:101-108`, `src/ui/window.rs` (folder-step:~3944,
update_paths call:~4577), `src/ui/crop_editor.rs`.

- **5.1 `update_paths` ordering (DS3).** Snapshot `(old_path, old_index)`;
  call `release()` (finishing the watch session against the **old** list)
  **before** replacing `imp.paths`; empty new list ⇒ after release, clear
  media state and show empty/search state (no stale playing item); reconcile
  `imp.watch_hash`/`file_settings` for the removed item. Extract the ordering
  into a small helper if it clarifies; keep public API unchanged.
  *Acceptance:* driver 0.3.3 (remove shown file, empty + non-empty variants)
  shows correct item and attributes watch time to the old file only.
  *Effort: M.*
- **5.2 Crop-edit lifecycle (B4, D9).** Record `crop_edit_path` at edit start;
  `finish_crop_edit` bails (just tears down) if `shown_path() != crop_edit_path`;
  call `finish_crop_edit(None)` at top of `release()`; in `key_handler`,
  while `is_crop_editing()` allow only Escape/Return/Tab/ISO_Left_Tab +
  crop-editor's own keys — block step/seek/thumbnail navigation actions.
  *Acceptance:* driver 0.3.5 — stepping during edit is blocked or cancels
  cleanly; Apply can never write another file's crop lock (assert stored
  lock's path). *Effort: M. Depends: 5.1 (same release path).*
- **5.3 `prepared` identity guard (DS13).** Capture the `media` object
  identity (ptr/`glib::Object` weakref compare) + index + path in
  `connect_prepared_notify` (~3473); proceed only if `imp.media` is still
  that object and path/index match. *Effort: S–M.*
- **5.4 Decode completion path guards (E-§4.1).** Add `shown_path() == path`
  (cloned path already captured) to guards at ~3529 and ~3571, matching
  `finish_load` (~3347) and backdrop (~3255) patterns. *Effort: S.*
- **5.5 Delayed-load single commit (DS23).** Move `prepare_watch` +
  `refresh_favourite` below the `delay_video` branch in `finish_load` so all
  per-item side effects happen only when the timer commits; keep the timer's
  existing index/path revalidation. *Effort: S.*
- **5.6 Folder-step generation guard (E-§4.2).** `window.rs:~3944-3962`:
  capture a navigation generation counter (increment on every manual
  navigation, pattern at `window.rs:3274`/`:4679`); async completion navigates
  only if generation and `current_path()` are unchanged. *Effort: S.*

**Phase gate:** drivers 0.3.3/0.3.5 pass; manual matrix (step during
decode/crop/delay, folder-watch removal empty/non-empty). Commits per step.

---

## Phase 6 — Multi-window mpv state (DS2, E-§4.10, E-§4.23; E-§4.27 guard belongs here too)

Branch: `fix/multiwindow-mpv`. Files: `src/mpv/stream.rs` (slots:411–474,
shared_player:523, event/frame routing:~503/1336), `src/mpv/mod.rs`
(watch_config:~146, socket:205–207/472–476/959, start_renderer:~877,
set_wakeup:~866), `src/mpv/render.rs` (RenderThread:~195), `src/ui/window.rs`
(watch_config registration:~399), `src/ui/thumbnail_bar.rs` +
`src/fs/thumbnail.rs` (`set_media_playing` call sites
`media_viewer.rs:3443, 3677`), `src/ui/video_preview.rs`.

- **6.1 Slot keying redesign (D2).** Replace thread-local singletons
  `SHARED/CURRENT/PREVIEW_SHARED/PREVIEW_CURRENT` with a thread-local
  `HashMap<WindowKey, SlotState>` where `WindowKey` is the owning window's
  `glib::Object` identity (weakref kept in the map value for cleanup) and
  `SlotState { player: Option<Rc<Player>>, current: WeakRef<MpvStream> }`
  per slot kind (Viewer/Preview). `MpvStream` learns its key at construction
  (pass owning window/viewer weakref through existing constructors);
  `Slot::current()`/event wakeups resolve through the key. Window
  `connect_destroy` removes the map entry (releasing its `Player`); stream
  drop clears `current` only if it still points at itself. No behaviour
  change within a single window. *Acceptance:* driver 0.3.2 — both windows
  play independently; closing one leaves the other untouched. *Effort: L–XL.
  Depends: D2.*
- **6.2 Preview + thumbnail-playing scoping; window-global click state.**
  Preview slots keyed the same way; `PENDING_CLICK` (`window.rs:4767`,
  E-§4.7): store the owning window's weakref in `HeldClick` and flush only
  when the press window matches, so a press in window B can never execute
  window A's held action with B's coordinates.
  `Thumbnails::set_media_playing` becomes register/unregister against a
  `HashSet<StreamId>` (per-window scope if thumbnails are per-window, else
  global refcount — verify ownership at implementation) so one window
  stopping cannot clear another's playing state. *Effort: M. Depends: 6.1.*
- **6.3 mpv.conf watcher fan-out (E-§4.10).** `mpv/mod.rs:~146`: replace the
  single monitor slot with a list of weak subscribers (prune-on-notify);
  `window.rs:~399` registers per window; a config change reloads every live
  viewer's properties. *Effort: S–M.*
- **6.4 mpv IPC socket ownership (E-§4.23).** Record `(dev, ino)` when a
  `Player` binds the per-process socket path; `Player::drop` unlinks only on
  inode match. (Alternative: unique per-player path — only if some consumer
  is shown to re-discover the path; inode check is the smaller change.)
  *Acceptance:* create player A, create B (same path), drop A → B's socket
  still connectable. *Effort: S–M.*
- **6.5 Render-thread replacement guard (E-§4.27, latent).** `start_renderer`
  (`mod.rs:~877`): if a renderer exists, `stop()`+join it before replacing;
  add `debug_assert!(self.renderer.is_none())` documentation of the invariant;
  `set_wakeup` (~866): free old callback only after quiescence (in-flight
  counter or set-once assert). Behaviour must be identical at today's single
  call site (`stream.rs:547-556`). *Effort: M.*

**Phase gate:** two-window driver clean incl. previews, `mpv.conf` reload in
both windows, old-player drop safety. This phase is the plan's highest-risk
refactor — land 6.1 alone first, soak, then 6.2–6.5.

---

## Phase 7 — Plugin lifecycle: context, generations, reload, VFS (B6–B9, D6a, M1, M8, E-§4.33–37, DS7, DS21, DS30)

Branch: `fix/plugin-lifecycle` (largest phase; split into 7A context/reload
and 7B VFS/validation sub-branches if needed). Files:
`src/plugins/mod.rs` (PENDING:97, IDLE:117, invoke_action_sync:658,
action_done:695, reload_one:854, track_signal:1150, remove_sources:1185,
set_plugin_setting:796), `src/plugins/python/{api.rs:21 with_context,193
action_done; mod.rs:73 sys.path,103 purge,129 deactivate,213 panel_destroyed,
226 run_idle; vfs.rs:83 Shared::call,142 retire,297 watch/SINKS,318 Watching,
332 thread_local,341 deliver_changes,442 read}`, `src/plugins/manifest.rs`,
`src/keybindings/actions.rs:1022-1066`, `src/keybindings/table.rs:46-51`,
`src/plugins/python/api.rs` timeout/idle registration (~133–164).

### 7A. Context + generation plumbing

- **7A.1 Callback-context capture.** Introduce
  `struct PluginCtx { id: String, generation: u64 }`. Wrap every registration
  site so the produced Rust closure/Python call carries its ctx:
  `rsimgv.ui.connect` callbacks, `ui.timeout_add` callbacks,
  `track_signal` signal callbacks, worker-thread completions fed to
  `run_idle`. Change `IDLE` (`mod.rs:117`) from `Vec<Py<PyAny>>` to
  `Vec<(PluginCtx, Py<PyAny>)>`; the pump drops entries whose generation ≠
  the manager's current generation for that plugin (or plugin disabled).
- **7A.2 Wrap every entry point.** Single helper
  `run_with_ctx(ctx, f)` (wrapping `api::with_context`, `api.rs:21`) used by:
  GTK `ui.connect` callbacks, timeout callbacks, `run_idle` pump,
  `deactivate` (`python/mod.rs:129`), `panel_destroyed` (`:213`), signal
  callbacks — joining the already-wrapped `load_inner`/`invoke_action`/
  `on_event`/`create_panel`/filesystem calls (B8 merged list).
  *Acceptance:* test plugin calling `host.config_path()`,
  `host.plugin_id`, `request_reload`, `ui.disconnect_all` from
  connect/timeout/idle/deactivate contexts all succeed (no "plugin context
  is missing", id ≠ None, generation = current). *Effort: M–L.*
- **7A.3 Sync-action completion from any thread (M1, D3).** First inspect
  `data/plugins/` examples + `clients/` usage of `rsimgv.action_done()`.
  Replace thread-local `PENDING_ACTION`/`ACTION_LOOP` (`mod.rs:97-105`) with
  a process-wide `Mutex<HashMap<Token, Pending>>`; `invoke_action_sync`
  mints a token, stores (sender/loop, deadline); Python `action_done`
  resolves by token (explicit optional parameter with compat shim: absent
  token ⇒ fall back to the context's in-flight token on the GTK thread —
  worker-thread callers must pass the token they received via the sync
  invocation's return/context). Nested `MainLoop` re-entry keys on token so
  completions cannot quit the wrong loop. *Acceptance:* plugin finishing
  `action_done` on its own worker thread completes the IPC call promptly
  (no 180 s hang); re-entrant sync action from inside a sync action returns
  its own result. *Effort: L. Depends: D3, 7A.1.*
- **7A.4 Panel de-duplication on reload (D6a).** Track live panels as
  `HashSet<(PluginId, panel_id, WindowKey)>` in the manager (filled by
  `add_panels`, cleared by `panel_destroyed`/`remove_panels`); `build_panels`
  skips existing triples; `reload_one` removes the reloaded plugin's panels,
  then adds **only that plugin's** panels per window. *Acceptance:* reload
  plugin A with B also running → B's panel count unchanged in every window.
  *Effort: M.*
- **7A.5 Action registry replacement (B6).** `register_plugin_action`
  returns an entry token; manager stores tokens per plugin; `reload_one`
  unregisters old tokens (entries removed from the registry map; the
  `Box::leak`ed strings stay leaked — names are static) and registers the new
  manifest's actions (incl. canonicalised `default_keys`, see 7A.7).
  *Acceptance:* rename/remove an action in a manifest, reload → old name
  unbindable/unknown to IPC (`remote.rs:193` find fails), new name bindable.
  *Effort: M.*
- **7A.6 Unload/disable/shutdown completeness (B9, E-§4.34, E-§4.37, M8-ii/iii).**
  (i) `track_signal`: store `(widget WeakRef, signal id, plugin)`; disconnect +
  erase on `panel_destroyed` and on unload. (ii) `ui.timeout_add` ids:
  untrack on `source_remove` **and** on natural expiry (wrap source callback
  to erase its id before returning `false`); `remove_sources` then never
  calls `g_source_remove` on a stale id. (iii) `purge`: remove the plugin's
  `sys.path` entries (record them at insertion, `python/mod.rs:73-80`) and
  purge module names under both legacy and new encodings (D10).
  (iv) Module-name encoding: unambiguous escaping of `-` and `.` (D10);
  `a-b` and `a.b` produce distinct module trees. (v) `shutdown()`
  (`mod.rs:1130-1146`): also retire filesystems, remove panels, sources,
  signals — not only deactivate. *Acceptance:* disable a plugin → its path
  gone from `sys.path`, its panels/signals/timers dead, its idle queue
  dropped; colliding-id plugins coexist. *Effort: L.*
- **7A.7 Manifest validation hardening (M8-i, E-§4.35).** In
  `Manifest::validate` (+ a manager-level scheme registry at `discover`):
  duplicate action ids rejected; filesystem schemes unique across **all**
  plugins (not just built-ins/own); `default_keys` canonicalised through the
  chord parser (`keybindings/table.rs:46-51` consumes canonical form —
  `Ctrl+P`-style defaults must resolve); `entry` canonicalised and required
  to stay inside the plugin dir. *Acceptance:* unit tests per rule.
  *Effort: M.*

### 7B. Python VFS robustness

- **7B.1 Deliver to all matching sinks (DS7).** `deliver_changes`
  (`vfs.rs:341-362`): call every matching sink (dedupe by sink `Arc` identity
  if the same sink registered twice). *Acceptance:* watched dir + watched
  parent both receive a move/removal event. *Effort: S.*
- **7B.2 Bounded, chunked draining (E-§4.33).** Cap the `notify` queue
  (drop/coalesce beyond a bound, e.g. 10k with per-path coalescing — matching
  the existing change-coalescing semantics in `fs/changes.rs`); pump drains a
  time/bytes budget per idle tick instead of everything at once, so a chatty
  plugin cannot freeze the GTK thread. *Effort: M.*
- **7B.3 Don't hold the FS lock across Python; retire must interrupt.**
  `Shared::call` (`vfs.rs:83-91`): clone the inner provider `Rc`, drop the
  mutex before the Python call, re-acquire after. `retire()` (`:142-145`):
  check the flag **before** attempting the call (early-out) and make
  `Watching::drop` (`:318-329`) always attempt `unwatch` (remove the
  retired-check short-circuit, or route through a detached cleanup).
  *Acceptance:* hung plugin method → its FS threads abandon; `retire` returns
  promptly; unwatch still issued. *Effort: L (lock redesign — take care).*
- **7B.4 Read-path memory + truncation (DS21, E-§4.33).** `PythonFile::read`:
  keep excess bytes in a per-file leftover buffer returned on subsequent
  reads (never silently drop plugin over-read). `VfsFile::read(None)`:
  stream in chunks (or cap with explicit error) instead of whole-file
  `read_to_end`. *Acceptance:* plugin ignoring `read(n)` size round-trips
  losslessly; huge file `read(None)` doesn't spike memory.
  *Effort: M.*
- **7B.5 Sink registry thread-safety (E-§4.33 suspicion).** Replace the
  calling-thread `thread_local! SINKS` (`vfs.rs:297-307`) with a process-wide
  `Mutex<HashMap<FsKey, Vec<Sink>>>`, or marshal `watch()` registration onto
  the main thread via idle. *Acceptance:* watch created from a worker thread
  still receives changes. *Effort: M.*
- **7B.6 Error visibility + kind contract (DS30).** `local_path`/`free_space`
  and friends: route Python exceptions through `vfs_error` logging instead of
  `.ok().flatten()`; reserve silent-`None` for genuinely-optional methods
  (document the list). `metadata`: `is_symlink ⇒ FileKind::Symlink` regardless
  of `is_dir`. *Effort: S–M.*

**Phase gate:** plugin scenario matrix (context from every entry point,
worker-thread `action_done`, reload panel/action counts, disable cleanup,
`a-b`/`a.b` coexistence, VFS move-event fan-out, chatty-plugin responsiveness).
This phase changes plugin-facing behaviour — call out compatibility in
commit messages/docs.

---

## Phase 8 — Storage & settings integrity (B10, B11, D8a, B15, M5-exp, M6-exp, D22, M9, M7, DS24, DS25, S1–S5)

Branch: `fix/storage-integrity` (split 8.1/8.2 atomic+locking from 8.3–8.7
SQLite/IPC if it grows). Files: `src/storage/atomic_file.rs`,
`src/settings/{backend.rs:40-147,311-352; storage.rs:55-215; mod.rs:64-78}`,
`src/storage/{file_settings.rs, media_index.rs:185-419,578-597,744,
watch_history.rs, favourites.rs, video_crops.rs, thumbnail_frames.rs,
metadata_store.rs}`, `src/fs/{metadata.rs:157, folder_sort.rs:40-70}`,
`src/services/remote.rs` (settings.update/reset, history/favourites.set),
`src/keybindings/table.rs` (M7).

- **8.1 Atomic write hardening (B11, D8a, S4).** Rewrite `atomic_file::write`
  (53 lines today): `OpenOptions::new().write(true).create_new(true)` temp;
  on unix, set temp mode from existing target's mode (`PermissionsExt`) else
  `0600` for config-class callers (add a `write_with_mode`/policy parameter —
  check all callers first: settings, file-settings, plugin config, playlist,
  folder-sort); collision on `create_new` retries with a fresh suffix
  (bounded). Symlink policy: if target is a symlink, resolve its target
  (one hop, loop-guarded, relative to the link's parent) and rename over the
  **target**, preserving the link. Keep file+dir fsync. Migrate the
  predictable-name exposure away (pid+n remains but `create_new` makes
  pre-planting fail safe). *Tests:* mode preserved (`0600` stays `0600`),
  symlink intact + target updated, pre-planted temp doesn't get followed,
  crash-orphan suffix pattern recognised by Phase 9 sweep.
  *Acceptance:* existing atomic test + new mode/symlink tests.
  *Effort: M. Depends: D4 (mode setting is std-only on unix — no libc needed).*
- **8.2 Cross-process write serialisation (B10, M5).** Add `libc` (D4);
  `flock` a `<file>.lock` file around: settings backend `apply()`
  load→merge→save (`backend.rs:106-130`), the batch path (`:311-352`),
  `FileSettings::save`, `folder_sort` save. Hold the process `Mutex` as today
  *inside* the flock. Lock only for the IO section (no callbacks under lock).
  *Tests:* two backend instances in one process with interleaved applies
  (extend `settings/tests.rs` beyond the current sequential-only coverage);
  manual two-process write loop. *Effort: M–L. Depends: D4.*
- **8.3 Merge-error honesty (M5-exp, S2, S3).** (i) `read_mapping`-style
  loaders return `Result`: `NotFound ⇒ empty`, other errors ⇒ abort save with
  error (file-settings, folder-sort). (ii) S2: on successful `refresh()`/
  reload of a previously-unparseable file, clear `writable=false`
  (`backend.rs:56-62`) so settings become writable again without restart
  (confirm D5). (iii) S3: per D5, if the file existed at startup and is now
  missing at `apply` time, surface an error instead of silently resurrecting
  a one-change file. *Effort: M.*
- **8.4 Settings watcher on parent dir (S1).** `backend.rs:190-214`: monitor
  the parent directory, filter events by filename (survives atomic rename
  inode replacement). *Test/integration:* external edit after an in-app save
  is observed. *Effort: M. Depends: D5.*
- **8.5 FileSettings migration fallback (D22).** `migrate_file` returns
  `Result`; `for_file` on rename failure reads the **old** file (read-only
  fallback) and logs; strengthen the existing test to assert contents loaded
  via `for_file`, not mere existence. *Effort: S.*
- **8.6 Single shared SQLite connection (B15, D6).** Introduce
  `storage::media_index::shared() -> Option<Arc<Mutex<MediaIndex>>>`:
  open+migrate **once**, inside `BEGIN IMMEDIATE` for the version
  check/rebuild (commit, then `VACUUM` outside the transaction — VACUUM
  cannot run inside one); set `busy_timeout` (keep ≥5 s). Convert the five
  wrappers (`WatchHistory`, `Favourites`, `VideoCrops`, `ThumbnailFrames`,
  `MediaInfo` in `fs/metadata.rs`) from own-`open` `OnceLock`s to clones of
  the shared handle. Reject `user_version > VERSION` with a clear
  "database is newer than this build" error (DS24) — that specific failure
  may be cached; all other open failures must **not** cache `None` forever:
  retry on next use (throttle retries, e.g. ≥5 s backoff stored alongside)
  (M6-i). *Tests:* two wrappers share one connection (identity/coherence);
  newer-version fixture rejected; transient-failure-then-success retry.
  *Effort: L. Depends: D6.*
- **8.7 Transactional writes + DB hygiene (M6-ii/iii/iv).** Wrap
  `record_watch` (`media_index.rs:397-419`) and `clear_watch` (`:578-584`) in
  `unchecked_transaction()` (pattern at `:744`). `heat()` (`:449-466`): cap
  bucket index before `resize` (bound by a sane constant tied to write-path
  slice lengths at `:438-441`; over-cap ⇒ truncated/empty result, no alloc).
  `probe_word` GC: delete orphan words (`NOT IN (SELECT …)`) in `forget()`
  path (`:778`) and once at `open`. *Effort: M.*
- **8.8 Atomic IPC multi-key writes (M9).** Expose backend batch apply
  (`backend.rs:311-352`) to `remote`: `settings.update`/`reset` validate all
  keys+values first (dry-run type-check), then one batch commit. `history.set`:
  validate `rating`/`plays`/`views`/`watched_seconds` ranges **before** any
  write. `favourites.set`: validate whole batch before applying any item
  (single DB transaction where the store allows). *Effort: M. Depends: 8.6/8.7
  for DB-side atomicity, 8.2 for file-side.*
- **8.9 Keybindings load validation (M7).** `table.rs:370-375`: require
  `schema == 2` (else problem + no changes applied); non-mapping root ⇒
  problem. `binding_of` shape failures (`Ok(None)` cases) become reported
  problems; `apply_yaml` keeps an action's previous bindings if any of its
  entries failed; detect same-context chord conflicts on load using the
  editor's `insert_replacing` conflict logic (`:299-310`) and report them.
  *Tests:* YAML fixtures for wrong schema, typo'd entry (action stays bound),
  conflicting chords. *Effort: M.*
- **8.10 Schema-key validation (DS25) + YAML depth cap (S5).**
  `settings/mod.rs:64-78` `check_schemas`: also verify every shipped key
  exists in its installed-schema group (`gio::SettingsSchema::keys`), report
  missing keys at startup like missing groups. `settings/storage.rs`
  `walk`/`insert_segments` (`:55-68, 180-196`): depth cap (e.g. 100) ⇒ treat
  as corrupt-document error path, never recurse unbounded. *Effort: S–M.*

**Phase gate:** concurrent-writer tests pass; mode/symlink tests pass;
two-process migration manual check; mode of an upgraded `0600` config remains
`0600` after a settings change.

---

## Phase 9 — Main-thread & worker robustness (DS15, M10, DS9, B17, E-§4.20, E-§4.21-exp)

Branch: `fix/threading-robustness`. Files: `src/services/remote.rs` (handle
dispatch), `src/storage/upscaled.rs:57-81`, `src/ui/image_canvas.rs:902-923`,
`src/ui/media_viewer.rs:1841-1864`, `src/fs/{metadata.rs:251-328,
thumbnail.rs:52,235,366,391-704,792-846,1058-1066,1306-1334,1390,
store.rs:602-627}`, `src/vfs/{mod.rs:203-256, cache.rs:41-101}`.

- **9.1 Offload `remote` read-heavy methods (DS15).** Audit every `remote`
  method on the GTK dispatcher; for `files.list`, `files.search`,
  `files.state`, `metadata.get`, `thumbnails.get`, `upscaled.path`,
  `history.get`: compute the `Value` in `gio::spawn_blocking` (existing
  pattern: `vfs/mod.rs:203`, `mpv/stream.rs:707`) and reply via the existing
  `Call::respond` from the worker; keep cheap/stateful methods (settings,
  actions, set-writers) on the GTK thread. Preserve per-method error shapes.
  *Acceptance:* large-tree `files.list`/`files.search` (20k entries) no longer
  blocks window interaction (manual timing in driver). *Effort: L.*
- **9.2 Upscaled hashing off-thread + bounded cache (DS15).** `content_key`
  full-file hash moves into `spawn_blocking` at the `toggle_upscaled`/
  `toggle_compare` call sites (async UI flow, generation-guarded like other
  viewer async ops — coordinate with Phase 5 patterns); cap `KEYS`
  (`upscaled.rs:58`) with simple LRU eviction (order VecDeque + HashMap,
  cap ~512). `source_picture` texture download moves into the existing
  `spawn_future_local` + `spawn_blocking` resample path
  (`image_canvas.rs:920-923`). *Effort: M.*
- **9.3 ffprobe-absent fallback (DS9).** `metadata.rs:316-328`: distinguish
  spawn-failure from probe-failure — on spawn failure continue with
  `Value::Null` so `size_from_header` runs; cache "ffprobe absent" negative
  result (process-lifetime `AtomicBool`, rechecked never) to stop per-request
  retry; reconcile the contradictory comments (`metadata.rs:3` doc vs `run`
  comment). *Tests:* PATH without ffprobe → picture size from header.
  *Effort: S–M.*
- **9.4 Timeouts/cancellation for blocking reads (M10-iii).** `content_hash`,
  `blocking::local_copy`, `blocking::read` (`vfs/mod.rs:252-256`): thread a
  `gio::Cancellable` through, checking it between chunks (hash/read in
  ≤1 MiB chunks); add a watchdog deadline at job level. `MediaInfo`: guarantee
  `running` decrements on *every* exit path (incl. abandon) and abandoned jobs
  release their slot after deadline (generation-stamped slots in
  `thumbnail.rs:792-804` similarly) so 3 stalls can't permanently disable
  metadata/thumbnails. *Effort: L.*
- **9.5 `run_within` output cap + process-group kill (M10-ii).**
  `thumbnail.rs:1306-1334`: reader thread caps accumulated bytes (e.g.
  16 MiB → kill + error); spawn child in its own process group
  (`CommandExt::process_group(0)`), kill the group on timeout/cancel, then
  join the reader (bounded join). *Effort: M.*
- **9.6 Bounded failure set + bounded listing channel (M10-i/v).**
  `failed` set (`thumbnail.rs:235, 870`): LRU cap reusing the `Holders`
  bounding pattern; evict oldest on insert. `read_batches`
  (`store.rs:602-627`): replace `futures_channel::mpsc::unbounded` with a
  bounded channel (bridge the blocking worker with `sync_channel` →
  forwarder, or async-send with backpressure — choose by the worker's thread
  model at implementation). *Effort: M.*
- **9.7 VFS copy-cache race (M10-iv).** `vfs/cache.rs`: refcount materialised
  copies (increment on `materialise` return, decrement on consumer release —
  or age-grace: `trim` skips copies younger than N minutes / in-use by open
  jobs); single-flight dedupe for concurrent same-source materialisations.
  *Effort: M.*
- **9.8 RefCell reentrancy + cancellable RAII (E-§4.20).** In
  `thumbnail.rs:391-397, 469-472, 499, 684` and `metadata.rs:217, 259-264`:
  collect `wanted()` flags, drop the borrow, then evaluate callbacks.
  `make_cancellable` (`thumbnail.rs:1058-1066`): RAII guard clearing the
  thread-local on `Drop` (panic-safe). *Effort: S–M.*
- **9.9 Temp-file sweep hygiene (B17, E-§4.21-exp).** Thumbnail sweep
  (`thumbnail.rs:269-299`): delete only `*.tmp` older than a grace period
  (1 h) — never a concurrent instance's fresh write. Extend startup sweep to
  config-dir orphans (`*.tmp` beside settings/playlist/folder-sort, older than
  7 days) using the 8.1 naming pattern. *Effort: S.*

**Phase gate:** corrupt-tree browse memory bounded; hung-FS fake provider
times out and metadata recovers; UI responsive during 20k search; ffprobe-less
picture sizes correct.

---

## Phase 10 — MediaViewer-adjacent & fs/playlist low sweep (E-§4.1–5,13–22 residuals, DS17, B16, B18-exp, S6, S7)

Branch: `fix/low-sweep-1`. Many are one-liners; batch by file. (Items already
covered in Phases 3–9 are cross-referenced, not repeated.)

- **10.1 Stale-async guards (rest).** FsTree snapshot-restore
  (`fs_tree.rs:629-640`, E-§4.3): weak capture + `reveal_generation`-style
  gate, retry budget kept. Properties load/refresh (`properties.rs:242-256,
  782-799`, E-§4.4): capture `refresh_generation` at start; after each
  `await`, bail if changed (no `watch_files()`/`start_count()` resurrection).
  *Effort: S each.*
- **10.2 Bounded miscellany.** `scroll_memory` (`browse_view.rs:1857`,
  E-§4.5): cap 256 entries LRU (same constant style as `MAX_CACHED_SCANS`).
  Latent panics (E-§4.13): `fit_count` callers guard `offset < len`;
  `image_canvas.rs:432` bounds-check the final chunk slice; `crop_editor.rs:195`
  clamp only when `most >= 0` else skip. *Effort: S.*
- **10.3 Playlist correctness (B16).** `playlist/mod.rs`: `retain()` also
  retains `titles` by `members`; `set_title` checks membership;
  `PartialEq` add `durations` (audit `==` call sites/tests first — semantics
  change). *Test:* remove+re-add restores default title, compares equal to
  fresh playlist. *Effort: S.*
- **10.4 Favourite hash widening (E-§4.17, D7).** `vfs/favourites.rs:32,48`:
  write u64 xxhash (hex) in entry names; `resolve()` tries u64 name, falls
  back to legacy u32. *Effort: S–M.*
- **10.5 TOCTOU-safe open (E-§4.18).** `vfs/local.rs:90-97`: open first
  (`O_NONBLOCK` on unix), `fstat` the fd, reject non-regular files, clear
  nonblock; apply same open-then-check to `set_mode` path. *Effort: M.*
- **10.6 Walk hardening (B18-exp).** `fs/walk.rs`: iterative stack with
  visited-set (by `Location`/canonical path) + depth cap; single `children()`
  snapshot per directory feeding both file and subdir lists (fixes the
  two-snapshot divergence); bound `previous_folder` descent; `Location::
  from_uri` (`vfs/location.rs:87-90,123-126`): iterative parse with depth cap.
  Optional cancellation token parameter threaded from existing cancellables.
  *Effort: M.*
- **10.7 Symlink normalisation + accounting (DS17, E-§4.22).**
  `properties.rs:802-816`: lexically resolve `.`/`..` for local targets
  (component-stack normaliser, no filesystem access) before constructing the
  `Location`. `count_contents` (`fs/properties.rs:138-147`): replace O(n²)
  `outermost()` stats with a sorted-set pass; dedupe exact duplicates per
  documented semantics; `LocalProvider::usage` symlink size 0 like the default
  provider (`provider.rs:214`); DB/probe casts (`metadata.rs:52-53`,
  `media_index.rs:710-716`) → `try_from`/saturating. *Effort: M.*
- **10.8 Media edge-input hardening (S6).** `media/orientation.rs:90-111`:
  precondition-check `len == w*h*4` (return input/clone unchanged + log on
  mismatch in release, assert in debug). `media/timeline.rs:158-174`: clamp
  `CropRect` to non-negative, zoom/speed to finite ranges on load.
  `media/chapters.rs:39,47`: `saturating_add`/checked arithmetic.
  `search/query.rs:316` f64 size compare (S7): switch to `i128` compare if
  one-line, else record wont-fix rationale in plan. *Effort: S–M.*
- **10.9 Overlay template recursion caps (E-§4.36).** `overlay/template.rs`:
  depth cap (~32) in `Parser::property` (:106) and `render_into` (:169-190)
  returning errors instead of recursing (this also bounds `Template` drop
  recursion); `overlay/mod.rs:1172-1185` `Layout::from_json`: cap
  element/parts/string counts at load. Input is IPC-settable via
  `viewer.overlay-layout` (H1) — if Phase 1 slips, pull this step forward
  ahead of it. *Tests:* deeply nested `${a:${a:…}}` rejected, not aborted.
  *Effort: S–M.*

---

## Phase 11 — FFI/GL/render latent hardening (B19-exp, E-§4.23–32 residuals, E-§4.29-exp)

Branch: `fix/ffi-hardening`. Files: `src/mpv/{mod.rs:67-71,315-343,642,719-726,
756-764,866-879; sys.rs; gl.rs:44-68,95-108,188-324; render.rs:134-139,
195-254; svp.rs:82-83,122-176,204-207}`, `native/pygobject_bridge.c`.

- **11.1 `read_frame` validation (B19).** `mod.rs:315-343`: `width>0 && height>0`,
  `stride >= width*4` (checked), `checked_mul(stride, height)` +
  `try_from` to `usize`; reject (return `None`) on any failure. Same treatment
  at `mod.rs:642`, `render.rs:254`. `chapters()` (`mod.rs:719-726`): fetch the
  chapter-list property once instead of 2 sync reads/chapter; cap iterations
  defensively. *Effort: M.*
- **11.2 GL renderer error paths (E-§4.26).** `gl.rs:225-226`: `clear_current()`
  before propagating `Functions::load()?` (mirror `:95-99` pairing);
  loader cache (`:62-68`) caches only `Some` (retry `None` on next current
  context); check `make_current()` results (`:95,225`) → error state instead
  of proceeding blind; check `gen_framebuffers` (`:229`); null-check
  `glFenceSync` (`:297`) before handing to GTK. *Effort: M.*
- **11.3 Orphaned GL completions (E-§4.25).** Keep a handle to the
  `Finished` vec `Arc` beyond `GlRenderer`; drain+delete in
  `free_render_context` (`gl.rs:103-108`) while the context is current.
  *Effort: M.*
- **11.4 Render-gate ordering (E-§4.28).** `mod.rs:756-764`: clear
  `events_pending` only **after** the drain completes (or generation counter);
  preserve the rotation-`VIDEO_RECONFIG` invariant from the comment at
  `:488-492`. *Effort: S–M (careful — concurrency; add stress comment).*
- **11.5 Panic containment at FFI boundaries (E-§4.30).** `catch_unwind` in
  `call_wakeup` (`mod.rs:67-71`) and `frame_may_be_ready` (`render.rs:134-139`);
  wrap render-thread body so a `deliver` panic logs and exits via the normal
  quit path (thread restart or clean player teardown — decide: log + mark
  renderer dead, next `start_renderer` recreates). *Effort: M.*
- **11.6 SVP script path safety + error caching (E-§4.31).** `svp.rs:204-207`:
  pass plugin paths via environment variables (like scripts argv/env, Ember
  §6 clean pattern) instead of interpolating into single-quoted Python;
  `embedded_plugins()` (`:155-176`): cache only `Ok`, retry `Err` on next call.
  *Effort: S–M.*
- **11.7 pygobject bridge flag (E-§4.32).** Grep all bridge callers; if always
  GIL+main-thread (expected), make `ready` `_Atomic int` in C11 and document
  the invariant at the declaration (`native/pygobject_bridge.c:12-24`).
  No behaviour change. *Effort: S.*

**Phase gate:** Meson build with python feature; manual video rotation/
resize/SVP smoke; teardown with live textures shows no GL errors in logs.

---

## Phase 12 — Build & developer experience (E-§4.38, E-§4.39)

Branch: `fix/build-dx`. Files: `build.rs`, `meson.build:57-90`, `dev.sh`,
`scripts/test.sh`, `build-aux/cargo-build.sh`, `src/main.rs:104`,
`src/mpv/svp.rs:82-83`, `README.md:119-121`.

- **12.1 pkg-config status check (E-§4.38).** `build.rs:6-21`: check
  `output.status.success()`, panic with stderr on failure (matching the
  correct sibling at `:49-51`); parse `-I` flags honouring backslash-escaped
  spaces instead of naive `split_whitespace`. *Acceptance:* simulate missing
  `gio-2.0` (fake `PKG_CONFIG_PATH`) → clear error naming the package.
  *Effort: S.*
- **12.2 Plain `cargo build` fallback (E-§4.39, D8).** Inspect exactly what
  Meson produces: `gnome.compile_resources(..., gresource_bundle: true)` →
  bundle path fed via `RSIMGV_GRESOURCE`; SVP plugins bundle format from the
  custom target. In `build.rs`: if env vars absent, generate equivalents into
  `OUT_DIR` (`glib-compile-resources` for the gresource; replicate the SVP
  bundle with the same tooling Meson uses) and emit
  `cargo:rustc-env=RSIMGV_GRESOURCE=…` / `…SVP_PLUGINS=…` so `env!` resolves.
  Emit `cargo:rerun-if-changed` for the `.gresource.xml`/plugin inputs.
  *Acceptance:* fresh-clone `cargo build` (not `cargo check` — blocked)
  succeeds without Meson; Meson flow unchanged. *Effort: M–L. Depends: D8.*

---

## Phase 13 — Suspicion verification & wont-fix triage

Each Ember §5 suspicion gets a verdict recorded in the in-repo plan before
its fix (if any) is attempted; fixes already scheduled elsewhere cross-ref.

- **13.1 S1 watcher inode** — done in 8.4; verdict recorded with test result.
- **13.2 S2 writable-forever / S3 deleted-file** — decided in D5, implemented
  in 8.3; record final semantics in `docs/`.
- **13.3 S5 YAML depth** — capped in 8.10.
- **13.4 S6 media edges** — hardened in 10.8 (cheap clamps) rather than fully
  proven; record residual risk (hand-corrupted state only).
- **13.5 S7 f64 sizes** — fix or wont-fix note in 10.8.
- **13.6 E-§4.12 suspected cycles** — downgraded in 3.7 regardless (fix is
  free); record driver evidence.
- **13.7 E-§4.27 latent render-thread orphan** — guarded in 6.5; record
  single-call-site verification.

**Verdicts recorded (2026-12-16, second session):**

- **13.1 S1 (watcher inode):** confirmed and fixed in 8.4 — the settings
  monitor now watches the parent directory filtered by basename; a test
  covers an external rename-over edit being observed.
- **13.2 S2/S3:** decided per D5 default in 8.3 — a successful `refresh()`
  of a previously unparseable file clears `writable` (settings writable
  again without restart); a settings file that existed at startup and is
  missing at `apply` time is an error, while one missing at startup stays
  "create on first save". Documented in README's Configuration section.
- **13.3 S5 (YAML depth):** capped in 8.10 (depth 100 ⇒ corrupt-document
  path); settings documents in this app are shallow by construction.
- **13.4 S6 (media edges):** cheap clamps/checks landed in 10.8 rather than
  full proofs. Residual risk: hand-corrupted state files only (truncated
  buffers, out-of-range zoom/speed) — accepted, since all writers are
  in-tree and validate on load.
- **13.5 S7 (f64 sizes):** fixed in 10.8 — search size comparisons use
  `i128`; no wont-fix needed.
- **13.6 E-§4.12 suspected cycles:** downgraded in 3.7 regardless (the fix
  was free; no live cycle was demonstrated by the driver).
- **13.7 E-§4.27:** verified at the single `start_renderer` call site —
  the previous renderer is stopped/joined before replacement (Phase 11
  work, re-verified in Phase 6); `set_wakeup` is debug_asserted set-once.

**Phase 14.1 grep-audit results (2026-12-16, final tree):** zero
`OnceLock<Option<…>>` caching transient failures remain (the one survivor,
`fs_tree`'s OS-name cache, caches a missing `/etc/os-release` key — not a
transient failure — and is documented in code); zero unbounded
`read_to_end`/`read_line` on untrusted input remain (plugin VFS reads cap
at 32 MiB, `blocking::read` at 256 MiB, mpv reply lines and IPC lines are
capped); every production `expect` is an internal invariant (signal
argument unpacking, set-once fields, template objects, literal CStrings,
startup resource/display) — none reachable from user input. The only
unstored settings `connect_changed` ids are `main.rs`'s IPC/thumbnail
handlers, registered once at startup on the process-lifetime settings and
never disconnected by design.

---

## Phase 14 — Final sweep, docs, release-readiness

- **14.1 Grep audits (repeat of 3.1 inventory method):** zero remaining
  unstored `connect_changed` ids on process-lifetime objects; zero
  `OnceLock<Option<…>>` caching transient failures; zero unbounded
  `read_to_end`/`read_line` on untrusted input; production `expect` sites
  re-inventoried (target: only internal invariants remain, per Ember §1
  baseline of 1 reachable panic — E-§4.6 — now removed).
- **14.2 Documentation:** IPC token setup + `clients/python` migration note;
  plugin API changes (context guarantees, `action_done` token, module naming,
  panel/action reload semantics); settings migration notes (lockfile
  presence, watcher change); any behaviour changes from D5/D9.
- **14.3 Full verification (only as authorised):** Meson build; the test
  suite **only if the user explicitly requests it at this gate**; manual QA
  matrix — multi-window video/preview, crop/navigation, folder-watch removal,
  plugin reload/disable matrix, IPC negative suite (Phase 1 probes), corrupt-
  tree browse, SVP on/off with inverted fps bounds, settings two-instance
  writes, ffprobe-less picture sizes.
- **14.4 Handoff per `CLAUDE.md` §10:** final diff review (staged+unstaged),
  branch list + commit list, verification actually run vs skipped, known
  limitations/wont-fixes (S7 if so decided, residual S6 risk). No merge/push
  without explicit request.

---

## Appendix A — Coverage matrix (every source finding → step)

| Source | Phase/step |
|---|---|
| B1 (D1=E§4.24) crash handlers | 2.1 |
| B2 (D4/H3) FsTree strong capture | 3.2 |
| B3 (D4/M2) preferences rows | 3.3 |
| B4 (D12/M3) crop wrong-video | 5.2 |
| B5 (D10/H4) Reading/store | 4.1–4.5 |
| B6 (D6/M8) stale plugin actions | 7A.5 |
| B7 (D5/D20/M8) idle generation | 7A.1–7A.2 |
| B8 (D5/M8) missing context | 7A.2 |
| B9 (D20/E§4.34) track_signal pinning | 7A.6 |
| B10 (D8/M5) settings RMW races | 8.2, 8.3 |
| B11 (D8/S4) atomic umask | 8.1 |
| B12 (D14/H5) IPC unbounded threads/lines | 1.5 |
| B13 (D14/H1) serve_unix unlink | 1.2, 1.3 |
| B14 (D11/M2) media_overlay WATCHERS | 3.5 |
| B15 (D19/M6) five SQLite conns | 8.6 |
| B16 (D16/E§4.16) playlist titles/equality | 10.3 |
| B17 (D18/E§4.21) .tmp sweep | 9.9 |
| B18 (D28/E§4.19) recursive walk | 10.6 |
| B19 (D26/E§4.29) mpv dims overflow | 11.1 |
| DS2 shared mpv windows | 6.1, 6.2 |
| DS3 update_paths | 5.1 |
| DS4a overlay_editor Rc cycle | 3.4 |
| DS6a panel duplication | 7A.4 |
| DS7 sinks.first() | 7B.1 |
| DS8a symlink target replaced | 8.1 |
| DS9 ffprobe fallback | 9.3 |
| DS13 prepared stale callback | 5.3 |
| DS14a post-timeout execution; stop unlink | 1.7; 1.2 |
| DS15 main-thread blocking/upscaled cache | 9.1, 9.2 |
| DS17 symlink `..` normalisation | 10.7 |
| DS21 Python read truncation | 7B.4 |
| DS22 FileSettings migration | 8.5 |
| DS23 double prepare_watch | 5.5 |
| DS24 newer DB accepted | 8.6 |
| DS25 schema keys not groups | 8.10 |
| DS27 setlocale per Player | 2.5 |
| DS29 CLI `-` filtering | 2.4 |
| DS30 plugin FS errors + symlink kind | 7B.6 |
| H1 unauthenticated IPC (security) | 1.1, 1.3 |
| H2 set-setting traversal | 1.4 |
| H5 stop() live connections | 1.6 |
| M1 sync action_done thread-loss | 7A.3 |
| M2 ~80 handlers/window etc. | 3.2–3.3 |
| M4 SVP clamp panic | 2.2 |
| M6 cached None / non-tx / probe_word / heat | 8.6, 8.7 |
| M7 keybindings load | 8.9 |
| M8 sys.path / module collisions / validation gaps | 7A.6, 7A.7 |
| M9 IPC multi-key atomicity | 8.8 |
| M10 thumbnail/metadata robustness (i–v) | 9.4–9.6, 9.7 |
| E§4.1 picture-decode path guard | 5.4 |
| E§4.2 folder-step stale nav | 5.6 |
| E§4.3 FsTree restore override | 10.1 |
| E§4.4 Properties resurrect | 10.1 |
| E§4.5 scroll_memory cap | 10.2 |
| E§4.6 screenshot panic | 2.3 |
| E§4.7 PENDING_CLICK global | 6.2 (audit with Phase 6 globals) |
| E§4.8 surface handler dup | 3.2 |
| E§4.9 ItemGrid handler id | 3.6 |
| E§4.10 mpv.conf watcher slot | 6.3 |
| E§4.11 menus TRACKED prune | 3.5 |
| E§4.12 suspected cycles | 3.7 |
| E§4.13 latent panics | 10.2 |
| E§4.14 start_check callback | 4.3 |
| E§4.15 clear_under stale | 4.4 |
| E§4.17 favourite hash width | 10.4 |
| E§4.18 TOCTOU open | 10.5 |
| E§4.20 RefCell reentrancy/cancellable | 9.8 |
| E§4.21 orphan temps beyond thumbnails | 9.9 |
| E§4.22 count_contents/casts | 10.7 |
| E§4.23 Player::drop mpv socket | 6.4 |
| E§4.25 GL orphans | 11.3 |
| E§4.26 GlRenderer error path | 11.2 |
| E§4.27 render-thread replacement | 6.5 |
| E§4.28 render-gate race | 11.4 |
| E§4.29 chapters() sync reads | 11.1 |
| E§4.30 FFI panic containment | 11.5 |
| E§4.31 SVP path quoting/Err cache | 11.6 |
| E§4.32 pygobject flag | 11.7 |
| E§4.33 plugin VFS robustness | 7B.2, 7B.3, 7B.5 |
| E§4.34 stale GLib source ids | 7A.6 |
| E§4.35 manifest entry escape | 7A.7 |
| E§4.36 overlay template recursion | 10.9 |
| E§4.37 shutdown() completeness | 7A.6 |
| E§4.38 build.rs pkg-config | 12.1 |
| E§4.39 cargo build fallback | 12.2 |
| S1 settings watcher inode | 8.4 |
| S2 writable-forever | 8.3 |
| S3 deleted settings file | 8.3 |
| S4 atomic temp pre-plant | 8.1 |
| S5 YAML depth | 8.10 |
| S6 media edge inputs | 10.8 |
| S7 f64 size compare | 10.8 |

## Appendix B — Branch & commit map (suggested)

| Phase | Branch | Exemplar commits |
|---|---|---|
| 0 | `fix/audit-remediation` (plan copy) or per-phase from `main` | `docs: add audit remediation plan` |
| 1 | `fix/ipc-security` | `fix(ipc): require token on TCP/HTTP`, `fix(ipc): refuse non-socket unlink`, `fix(plugins): contain config id/key` |
| 2 | `fix/audit-quick-wins` | `fix: remove recursive crash signal handlers`, `fix(svp): normalise fps bounds before clamp` |
| 3 | `fix/settings-handlers` | `fix(ui): disconnect settings handlers on destroy`, `fix(ui): prune dead watcher subscriptions` |
| 4 | `fix/filestore-reading` | `fix(fs): drop-cancel Reading handles`, `fix(fs): retry failed listings` |
| 5 | `fix/mediaviewer-state` | `fix(viewer): release old item before swapping paths`, `fix(viewer): end crop edit on release` |
| 6 | `fix/multiwindow-mpv` | `refactor(mpv): key player slots by window` |
| 7 | `fix/plugin-lifecycle` | `fix(plugins): generation-tag idle/signal callbacks`, `fix(plugins): replace actions on reload` |
| 8 | `fix/storage-integrity` | `fix(storage): preserve mode and symlinks on atomic write`, `refactor(storage): share one MediaIndex connection` |
| 9 | `fix/threading-robustness` | `perf(remote): compute read-heavy methods off the GTK thread` |
| 10 | `fix/low-sweep-1` | `fix(fs): iterative bounded walk`, `fix(playlist): prune titles on retain` |
| 11 | `fix/ffi-hardening` | `fix(mpv): checked frame-dimension arithmetic`, `fix(gl): clear context on loader error` |
| 12 | `fix/build-dx` | `fix(build): check pkg-config exit status` |
| 13–14 | (in per-phase branches / final `fix/audit-sweep`) | `docs: document IPC token and plugin changes` |

Landing order: 0 → 1 → 2 → 3 → 4 → 5 → 6 → 7 → 8 → 9 → 10 → 11 → 12 → 13 → 14.
Phases 2, 10, 11, 12 are mutually independent and can be reordered freely;
Phase 6 before Phase 7's VFS work is preferred (both touch plugin/mpv
threading assumptions, and 6.5's render-thread guard simplifies 7B reasoning);
Phase 5 before Phase 9.2 (async toggle patterns shared).

---

*Provenance: plan derived from the two audit reports via
`rsimgv-ember-compare.md`; baseline facts (commit, file layout, pattern
availability) verified directly against `/home/user/Projects/rsimgv` on
2026-12-15 without modifying it. No code was changed, no branch created, and
no build/test was run in producing this plan.*
