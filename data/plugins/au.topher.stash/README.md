# Stash Browser — Python

Browses the library of a [Stash](https://stashapp.cc) server in a sidebar beside rsimgv's browse view, and opens
its scenes and images in rsimgv's viewer. It only reads from the server: nothing in the library is changed, and
play counts and resume positions are not sent back.

## Requirements

- A build of rsimgv with the `python` plugin feature enabled.
- A recent Stash server: images are read through `visual_files`, and groups need Stash 0.27 or newer.

## Use

Switch the plugin on under **Preferences → Plugins**, then set the server URL and, for a server with
authentication, the API key (Stash: *Settings → Security*). The sidebar appears on the right of the browse view;
drag its edge to widen it. Press `Ctrl+Alt+S` or choose **Show or hide Stash browser** from the main menu to hide
or show it. From the viewer, the same key goes back to browsing with the sidebar shown.

- Choose **Scenes**, **Images**, **Galleries**, **Performers**, **Studios**, **Tags** or **Groups**, search, and sort.
- Click a performer, studio, tag, group or gallery to list what is in it. The back button returns.
- Click a scene or image to open it. The browse view goes to the folder holding the file, and the viewer opens;
  use the back button of the browse view to return to the folder you were in.
- **Open all as folder** gathers every scene or image listed so far into one folder, so the viewer can step through
  them. Load more first to include more. In download mode, or for images, this fetches each item that is not local.

## How items are opened

| Case | What the viewer opens |
| --- | --- |
| This computer has the file | The original, with everything rsimgv does for a local file. |
| A video, `video_mode` is `stream` | A small playlist file holding the server's stream address. |
| A video, `video_mode` is `download`, or an image | A copy downloaded into the cache. |

A file counts as local when it is at the server's path, or at the path given by the mapping, and has the size the
server reports. For a server in a container that mounts `/mnt/media` as `/data`, set the mapping to
`/data=/mnt/media`. Images inside zip archives are always downloaded.

### Limits of streamed videos

The file rsimgv sees is the playlist, not the video, so thumbnails, seek previews and file properties describe the
playlist or are missing. Playback positions and other per-file settings are kept for it. If a stream does not play,
set `video_mode` to `download`.

## Cache and privacy

Downloads and playlist files are kept in `~/.cache/rsimgv/stash/`, and are not removed on their own. Choose
**Clear Stash cache** from the main menu to delete them. A playlist file contains the stream address, **including
the API key**; the files are readable only by you. rsimgv's viewing history and last folder record what you open,
as for any file. Thumbnails shown in the sidebar are held in memory only.

The API key is sent only to the configured server address. Addresses the server returns are moved to that address
first. Over plain `http` the key travels unencrypted, so use `https` beyond your own machine or trusted network.

## Configure

Use **Preferences → Plugins → Stash Browser**. The values are saved in
`~/.config/rsimgv/plugins/au.topher.stash/config.json`.

| Setting | Meaning |
| --- | --- |
| `server_url` | The server's address, such as `http://localhost:9999`. |
| `api_key_env` | The environment variable holding the API key (`STASH_API_KEY`). |
| `api_key_file` | A file holding only the API key, used when the variable is not set. Useful when rsimgv is started from the desktop. |
| `use_local_files` | Open the original file when this computer has it. |
| `path_map` | `server=local` folder pairs, one per line or separated by semicolons. |
| `video_mode` | `stream` or `download`, for videos that are not local. |
| `page_size` | Items fetched at a time. |
| `timeout_seconds` | How long a request may take to answer. |
