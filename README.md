<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/logo/logo-dark.svg">
  <img src="docs/logo/logo-light.svg" alt="rsimgv" height="96">
</picture>

**An integrated file explorer and media viewer for GNOME.**

Written in Rust with GTK 4 and libadwaita.

[Website](https://topher-au.github.io/rsimgv/) · [Documentation](https://topher-au.github.io/rsimgv/docs/index.html) · [Releases](https://github.com/topher-au/rsimgv/releases) · [Plugins](docs/PLUGINS.md)

[![Version](https://img.shields.io/github/v/release/topher-au/rsimgv?logo=github&style=for-the-badge&labelColor=24292f&color=0969da)](https://github.com/topher-au/rsimgv/releases/latest)
[![License](https://img.shields.io/badge/License-GPL--3.0--or--later-0969da?style=for-the-badge&labelColor=24292f)](https://github.com/topher-au/rsimgv/blob/main/LICENSE)
[![Status](https://img.shields.io/badge/Status-WIP-bf8700?style=for-the-badge&labelColor=24292f)](https://www.repostatus.org/#wip)

[![Rust](https://img.shields.io/badge/Rust-stable-b7410e?style=for-the-badge&logo=rust&logoColor=white&labelColor=24292f)](https://www.rust-lang.org)
[![GTK](https://img.shields.io/badge/GTK-4.14%2B-4a86cf?style=for-the-badge&logo=gtk&logoColor=white&labelColor=24292f)](https://www.gtk.org)
[![libadwaita](https://img.shields.io/badge/libadwaita-1.6%2B-3584e4?style=for-the-badge&logo=gnome&logoColor=white&labelColor=24292f)](https://gnome.pages.gitlab.gnome.org/libadwaita/)
[![Linux](https://img.shields.io/badge/Linux-platform-fcc624?style=for-the-badge&logo=linux&logoColor=black&labelColor=24292f)](https://www.kernel.org)
</div>

rsimgv puts a folder tree, a thumbnail grid, a full picture and video viewer and a playlist in one window, so you
can move through a large library of media without leaving it. Everything is an action you can bind to a key,
script, or drive from another program.

> **Status:** early development. Browsing, viewing, playlists, plugins and remote control work
> today. General file operations such as copy and move are not built yet, and the project is still changing quickly.

![rsimgv showing the sidebar with the folder tree rooted at home, the Pictures folder in the thumbnail grid, and the navigation and path bar](docs/screenshots/main-window.png)

## Contents

- [Features](#features)
- [Installation](#installation)
- [Usage](#usage)
- [Configuration](#configuration)
- [Plugins and automation](#plugins-and-automation)
- [Development](#development)
- [Project layout](#project-layout)
- [License](#license)

## Features

### Browser

A filesystem browser with a tree-style folder overview and a customizable media view.

- Sidebar folder tree rooted at `/` or home, with bookmarks, places, tabs, history and a clickable path bar.
  Servers and devices come through GVfs (`sftp://`, `smb://` …), archives through the Zip Archives plugin.
- Thumbnail grid, folders first in natural order: adjustable item size, folder placement, filename display,
  info fields (size, dates, type, resolution, duration, codec, views, rating …), sorting and filters
  (hidden files, media only, favourites only). Multi-select, properties, and scripts on the cursor item.
- Folder previews cascading a folder's first media, video previews as frame sequences or an embedded player,
  and search by name or attribute, optionally through subfolders.

### Media Viewer

The shared picture/video viewer, reached from browsing or the playlist.

- Thumbnail bar: show/hide, pin or float, dock on any side, resize, with or without names.
- Optional status bar and a customizable overlay (volume, speed, zoom and status displays, countdown,
  history, messages) you can place and style.
- Slideshow in order or shuffled, screenshot saving, viewing history, favourites (<kbd>H</kbd>), star
  ratings, and tag/performer/property editors where the filesystem supports them.

### Image Viewer

- Fit modes — window, width, height, cover (crops the overhang), original size — with fit cycling.
- Zoom (centre or pointer, adjustable step, remembering placement per picture), pan, rotate in quarter
  turns, mirror horizontally or vertically.
- Resampling quality choices, small-image enlargement, neighbour preloading, optional blurred background,
  and switching to an upscaled copy with side-by-side comparison when one exists.

### Video Viewer

Playback via libmpv (or GTK/GStreamer): play/pause, seek by time, frame or chapter, speed, volume, repeat.

- Framing: automatic or manual crop (lockable per file), aspect ratios, optional blurred backdrop.
- Optional SVP frame interpolation (embedded open-svpflow or your own SVP plugins), with per-file
  remembered settings, timed settings from a chosen position, and a choosable thumbnail frame.

### Playlist

- Build with <kbd>I</kbd> from viewed, marked or folder items (recursive, no duplicates); played from where
  it was left, wrapping at the ends, with shuffle kept alongside the made order.
- One playlist for all windows, kept between runs as XSPF; loads and saves M3U, M3U8, PLS and XSPF.
- Searchable, sortable columns, reordering, and docking beside browsing or detaching into its own window.

### Plugins

- Python plugins add actions and keybindings, menus, sidebar/viewer panels, settings, events and whole
  filesystems of their own (the bundled ones serve `zip://` archives and a Stash server's `stash://`).
- Off until enabled in **Preferences → Plugins**, where their settings live; reloading while developing is
  opt-in under the **Advanced** tab.
- Bundled plugins open archives, browse and sync Stash, describe and upscale pictures, chat about them with
  voice, serve the SVP socket and provide an MCP server — see the table under
  [Plugins and automation](#plugins-and-automation).
- Around them, shell scripts run on the current item, and remote control over Unix socket, TCP or HTTP with
  an Open WebUI tool in [`clients/open-webui`](clients/open-webui) lets other programs drive the app.

### Keybindings

- Almost anything you can do has a key, and the assignments are yours to change: a hundred built-in actions,
  your scripts and any plugin actions can each be bound to any chords you like, in the contexts where they
  apply.
- Press <kbd>F1</kbd> anywhere to see the keys in force there, and edit them under **Preferences → Controls**.

- Seven contexts — global, browsing, viewer, image, video, playlist and folder tree. One chord can mean
  different things in each context, and where contexts overlap the deeper one wins.
- Each binding chooses its chord, its context and, where the action takes one, a target or value: a move
  direction, a fit mode, seek seconds, a playback speed, a volume change, a script to run. The editor warns
  about clashes and says which binding wins; rebinding a chord in the same context replaces the old binding.
- Bindings are stored in `keybindings.yaml` beside the settings file — only the ones differing from the
  defaults are written, and the file can be edited by hand. Bindings from older versions are migrated to the
  current action names, and problems in the file are printed rather than silently ignored.

See the [documentation](https://topher-au.github.io/rsimgv/docs/index.html) for each feature in detail.

## Installation

### AppImage

The easiest way to run rsimgv is the prebuilt AppImage from the
[latest release](https://github.com/topher-au/rsimgv/releases/latest): download
`rsimgv-<version>-x86_64.AppImage`, make it executable (`chmod +x`) and run it — nothing to install.

<div align="center">

[![Download rsimgv for Linux](https://img.shields.io/github/v/release/topher-au/rsimgv?style=for-the-badge&label=Download&labelColor=24292f&color=0969da)](https://github.com/topher-au/rsimgv/releases/latest/download/rsimgv-26.12.0-x86_64.AppImage)

</div>

The bundle contains GTK, libadwaita, libmpv and a pinned CPython with PyGObject and VapourSynth, so Python
plugins and SVP frame interpolation (through libmpv's `vapoursynth` filter and the embedded open-svpflow
plugins) work without anything installed. It does not contain glibc, so it runs only on systems whose glibc
is at least as new as the build container's (Arch's current glibc).

### From source

Build-time requirements:

- Rust with `cargo` (the exact channel is pinned in `rust-toolchain.toml`; rustup selects it automatically)
- A C compiler and `pkg-config`
- GTK 4.14 or newer (`gtk4`) and libadwaita 1.6 or newer (`libadwaita-1`)
- libmpv (`mpv`)
- `sassc`, to compile the stylesheets
- `glib-compile-resources` and `glib-compile-schemas` (part of GLib)
- Optional: Python 3 development headers and PyGObject (`pygobject-3.0`) for plugins. They are built by
  default; pass `--no-default-features` to `cargo build` to leave them out.

```sh
git clone --recurse-submodules https://github.com/topher-au/rsimgv.git
cd rsimgv
cargo build --release

prefix=/usr/local
install -Dm755 target/release/rsimgv "$prefix/bin/rsimgv"
install -Dm644 data/au.topher.rsimgv.desktop "$prefix/share/applications/au.topher.rsimgv.desktop"
install -Dm644 data/au.topher.rsimgv.gschema.xml "$prefix/share/glib-2.0/schemas/au.topher.rsimgv.gschema.xml"
glib-compile-schemas "$prefix/share/glib-2.0/schemas"
install -d "$prefix/share/icons" "$prefix/share/rsimgv"
cp -a data/icons/hicolor "$prefix/share/icons/"
cp -a data/plugins "$prefix/share/rsimgv/"
```

Installing copies the binary, the GSettings schema, the application icons, the desktop file and the bundled
plugins into the prefix. The program embeds its interface, stylesheets and icons, so it needs nothing else
installed beside the libraries it links. Cloning without `--recurse-submodules` also works: run
`git submodule update --init` before building, as the build needs `third_party/open-svpflow`.

Alternatively, `packaging/appimage/build-in-container.sh` builds an AppImage inside an Arch container
(needs podman or docker) and writes `dist/rsimgv-<version>-x86_64.AppImage`.

## Usage

```sh
rsimgv [OPTION...] [FILE_OR_FOLDER...]
```

Each argument names a file, folder or URI. Without options, the first opens in the current tab of the open
window (or of a new window if none is open) and each following one opens in a new tab. A folder opens in its
tab, and a file opens in a tab on its folder with the file selected; a picture or video also opens in the
viewer. `--new-tab` opens every argument in a new tab instead, and `--new-window` every argument in a new
tab of a new window; with either flag and no arguments, the new tab or window opens at the default folder.
`--select-item` shows each argument's containing folder with the argument selected instead of opening it. A
running rsimgv takes the arguments of a second launch. `rsimgv --version` (also `-V`) prints the version, and
`rsimgv --verbose` (also `-v`) prints debug output.

Press <kbd>F1</kbd> for the keys in force where you are, <kbd>Ctrl</kbd>+<kbd>,</kbd> for the preferences,
and <kbd>I</kbd> to add the item under the cursor to the [playlist](https://topher-au.github.io/rsimgv/docs/playlist.html).

## Configuration

Settings are YAML in `~/.config/rsimgv/rsimgv.conf` (`RSIMGV_CONFIG` selects another file) and are applied the
moment they change, whether from the preferences dialog, the menu or the file. Metadata and the viewing history are
kept in `media-index.sqlite3` in the user's data directory (`RSIMGV_DATA` overrides its folder). A file that cannot
be parsed makes the settings read-only until it parses again, so it is never overwritten; external edits are picked
up even when an editor saves by replacing the file. Concurrent instances serialise their settings writes with a
`<file>.lock` beside the settings file. A `media-index.sqlite3` written by a newer build is refused (with a log
line) rather than rebuilt, so its history is preserved for that build.

```yaml
window:
  height: 640
  sidebar:
    width: -1
browse:
  info:
    fields:
      - size
      - modified
```

The [settings reference](https://topher-au.github.io/rsimgv/docs/settings.html) lists every setting and its default.

## Plugins and automation

Plugins are Python packages found in `$RSIMGV_PLUGINS` (when set), `$XDG_DATA_HOME/rsimgv/plugins` (usually
`~/.local/share/rsimgv/plugins`), each `$XDG_DATA_DIRS/rsimgv/plugins`, and any directories in the
`plugins.extra-directories` setting. None runs until it is switched on in **Preferences → Plugins**, where each
plugin's settings also live. Reloading plugins is opt-in, under the **Advanced** tab. See
[docs/PLUGINS.md](docs/PLUGINS.md) for the manifest, the Python API and the IPC behaviour.

| Bundled plugin | What it does |
| --- | --- |
| **Zip Archives** | Opens `.zip` and `.cbz` files as folders. |
| **Stash** | Browses and plays the scenes and images of a Stash server. |
| **LLM Screenshot** | Sends the viewer's picture or video frame to an OpenAI-compatible vision model and shows the description. |
| **AI Upscale** | Keeps upscaled copies of pictures, shown in the viewer, with a side-by-side comparison. |
| **LLM Chat** | A chat about the current picture in the sidebar and viewer, with memories, viewer control and voice. |
| **SVP Manager Socket** | Emulates the SVP manager's Unix socket so SVP's flow library and control plugin can complete their handshake. |
| **MCP Server** | Serves the Model Context Protocol so clients such as Claude Code or Open WebUI can drive rsimgv. |

The remote control interface is off by default. Enable a Unix socket, TCP or HTTP transport under
**Preferences → Integration → Remote control**; the [remote control reference](https://topher-au.github.io/rsimgv/docs/remote-control.html)
lists every method. The TCP and HTTP transports require an IPC token, generated at
`~/.config/rsimgv/ipc-token` (mode 0600) the first time one is enabled, or taken from the
`RSIMGV_IPC_TOKEN` environment variable; the Unix socket needs none.

## Development

`dev.sh` compiles the GSettings schema into the target directory, rebuilds with Cargo, and runs the app:

```sh
./dev.sh              # rebuild and run rsimgv
./dev.sh test         # rebuild and run the test suite
./dev.sh cargo check  # run a Cargo command with the schema set up
```

Tests need a display. On a machine without one, run them under `xvfb-run -a`.

**Versioning.** rsimgv is versioned by calendar, as `YY.MM.R`: the two-digit year, the month, and the revision
within the month starting at 0, so `26.12.0` is the first release of December 2026 and `26.12.1` the second.
Months 1–9 carry no leading zero (`27.1.0`), because Cargo requires valid SemVer, which forbids them. The
version in `[package]` in `Cargo.toml` is the one place it is written down: `--version`, the preferences'
About row, `rsimgv.__version__` for plugins, the website, the AppImage file name and the release tag
(`v26.12.0`) all derive from it, so a release bumps it there (and in `Cargo.lock`) and tags `v<version>`.

The website in [`site/`](site) is a static site built by `python3 site/build.py`.

## Project layout

```
src/
  main.rs            application startup, actions, icon theme registration
  hash.rs, logging.rs  content hashing; the --verbose log switch
  fs/                directory entries, lazy tree nodes, natural sort, folder sorting, thumbnails
  vfs/               locations, filesystem providers (local, GVfs) and cached copies
  keybindings/       keybinding table, chords and actions
  media/             picture orientation and resampling, chapters and timelines
  mpv/               libmpv player, video framing, and SVP frame interpolation
  overlay/           on-screen overlay templates
  playlist/          the playlist and its file formats
  plugins/           Python plugin discovery, manifests and the rsimgv Python API
  search/            search query parsing (name and attribute comparisons)
  services/          IPC, the remote control server, screenshots and user scripts
  settings/          GSettings settings and YAML storage
  storage/           atomic file writes, bookmarks, favourites, per-file settings, the metadata and viewing-history database
  ui/                widgets: window, folder tree, browse view, media viewer and playlist panel, path bar,
                     navigation bar, preferences, and the crop, overlay, tag, performer and property editors
native/              C helpers: the GObject subclass for GSettings (backend.c) and the PyGObject bridge
data/
  ui/                GTK XML templates for every window and widget
  style/             SCSS, compiled to CSS at build time
  icons/             application and symbolic icons (hicolor theme layout)
  plugins/           the bundled plugins
  *.gschema.xml      GSettings schema
  rsimgv.gresource.xml  bundle manifest
clients/open-webui/  an Open WebUI tool that speaks the remote control interface
packaging/           the AppImage build: container image, bundling and entry point
scripts/             the IPC screenshot helper and the test runner
third_party/         open-svpflow (a git submodule), built and embedded at build time
docs/                the plugin guide (PLUGINS.md), screenshots and other notes
site/                the website and documentation
```

The GObject subclass that connects GSettings to the YAML file is written in C (`native/backend.c`), because the
Rust bindings do not expose the trait needed to subclass `GSettingsBackend`. The application ID is
`au.topher.rsimgv`.

## License

rsimgv is released under the [GPL-3.0-or-later](LICENSE).
