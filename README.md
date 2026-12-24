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
- Edit mode, hiding the sidebars and blurred background while editing: rotate clockwise or counter-clockwise,
  flip horizontally or vertically, crop by selection with pixel X/Y/width/height fields and common aspect
  ratios (or free), and resize by percentage or absolute size, with an aspect-ratio lock, common sizes,
  fit-to-desktop, and a resampling filter choice. Changes stay in memory until Save writes them back to
  the picture's file or Save As writes a new file; the editing actions have their own Image Editor
  binding context and undo/redo within the current editing session. Leaving the editor with unsaved
  changes asks whether to discard, save as, or save them, and watch-time counting pauses while editing.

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
  voice and serve the SVP socket — see the table under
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

[![Download rsimgv for Linux](https://img.shields.io/github/v/release/topher-au/rsimgv?style=for-the-badge&label=Download&labelColor=24292f&color=0969da&logo=linux&logoColor=white)](https://github.com/topher-au/rsimgv/releases/latest)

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

Each argument names a file, folder or URI: a folder opens in its tab, a file in a tab on its folder with the
file selected (a picture or video also opens in the viewer), the first in the current tab and the rest in new
tabs. `--new-tab`, `--new-window` and `--select-item` change where arguments open, and a running rsimgv takes
a second launch's arguments. The [command-line reference](https://topher-au.github.io/rsimgv/docs/command-line.html)
lists every option.

Press <kbd>F1</kbd> for the keys in force where you are, <kbd>Ctrl</kbd>+<kbd>,</kbd> for the preferences,
and <kbd>I</kbd> to add the item under the cursor to the [playlist](https://topher-au.github.io/rsimgv/docs/playlist.html).

## Configuration

Settings are YAML in `~/.config/rsimgv/rsimgv.conf` (`RSIMGV_CONFIG` selects another file) and apply the moment
they change. Metadata and viewing history are kept in `media-index.sqlite3` in the user's data directory
(`RSIMGV_DATA` overrides its folder).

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

Plugins are off until enabled in **Preferences → Plugins** (see [Features](#features) for what the bundled
ones do); discovery, the manifest and the Python API are in [docs/PLUGINS.md](docs/PLUGINS.md).

The built-in MCP server is off until enabled under **Preferences → Integration → MCP server**; it then serves `http://127.0.0.1:8765/mcp` to MCP clients such as Claude Code (see
[docs/MCP.md](docs/MCP.md)).

The remote control interface is off by default. Enable a Unix socket, TCP or HTTP transport under
**Preferences → Integration → Remote control**; the [remote control reference](https://topher-au.github.io/rsimgv/docs/remote-control.html)
lists every method. TCP and HTTP require an IPC token (`~/.config/rsimgv/ipc-token`, mode 0600, generated the
first time one is enabled, or the `RSIMGV_IPC_TOKEN` environment variable); the Unix socket needs none.

## Development

`dev.sh` compiles the GSettings schema into the target directory, rebuilds with Cargo, and runs the app:

```sh
./dev.sh              # rebuild and run rsimgv
./dev.sh test         # rebuild and run the test suite
./dev.sh cargo check  # run a Cargo command with the schema set up
```

Tests need a display. On a machine without one, run them under `xvfb-run -a`.

For the source layout, technology, versioning and design notes, see the
[development documentation](https://topher-au.github.io/rsimgv/docs/development.html).

## License

rsimgv is released under the [GPL-3.0-or-later](LICENSE).
