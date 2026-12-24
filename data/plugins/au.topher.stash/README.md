# Stash

Browses the scenes and images of a [Stash](https://github.com/stashapp/stash) server as folders, and plays them in
rsimgv.

## Setting up

1. Switch **Stash** on under **Preferences → Plugins**.
2. Open its settings and enter the server's address, and an API key if the server asks for a login. The key is in
   Stash under **Settings → Security**. Instead of entering it, you can set it in the `STASH_API_KEY` environment
   variable.
3. Pick **Stash** under **Locations** in the sidebar, or type `stash:///` into the path bar.

| Setting | Default | What it is |
| --- | --- | --- |
| Server address | `http://localhost:9999` | The address of the Stash web interface. |
| API key | empty | Saved as plain text in the plugin's `config.json`. |
| API key environment variable | `STASH_API_KEY` | Read when no key is entered. |
| Timeout (seconds) | 30 | How long to wait for the server. |
| Send ratings, play history and favourites to Stash | on | See below. |
| Re-send the item in the viewer every (seconds) | 30 | How often what rsimgv holds of the item in the viewer is sent again. 0 turns it off. |
| Export all data to Stash | button | Sends everything rsimgv holds, as below. |
| Listen for Stash on a websocket | on | Listens for a websocket from Stash; see below. |
| Websocket listen address | `127.0.0.1` | Interface to listen on. A non-loopback address needs a token. |
| Websocket port | 9876 | Port to listen on. |
| Websocket token | empty | Sent by Stash to connect, when set. Saved as plain text. |
| MCP server address for websocket calls | `http://127.0.0.1:8765/mcp` | Where MCP calls from Stash are handed to rsimgv's MCP server. |
| MCP token for websocket calls | empty | Sent to that MCP server when it asks for one. Saved as plain text. |

## What is listed

```
stash:///
  Scenes/                  every scene
  Images/                  every image
  Galleries/<title> [id]/  the gallery's images
  Performers/<name> [id]/  the performer's scenes and images
  Studios/<name> [id]/     the studio's own scenes and images
  Tags/<name> [id]/        the scenes and images with the tag
  Saved Filters/<name> [id]/  what a saved filter on the server finds: its scenes or images, or the
                              performers, studios, tags, galleries or groups it finds
```

A file is named after its title, followed by `[s12]` for scene 12 or `[i34]` for image 34. The id is what finds the
file, so bookmarks and playlist entries keep working when a title changes. A scene or image with several files shows
the first.

## Files on this computer

If the path Stash gives for a file also exists on this computer, and the file there has the same size and
[oshash](https://github.com/stashapp/stash/tree/develop/pkg/hash/oshash), rsimgv reads that file instead of the
server: for playback, thumbnails, scripts and dragging to other applications. Nothing is streamed, and the API key is
not used for it. This works when Stash runs on this computer, or its library is mounted at the same path. A server
that sees the files under other paths, as in a container, is streamed from. Only the first file of a scene or image is
looked for, and an image without an oshash is always read from the server.

## Ratings, play history and favourites

rsimgv keeps a rating, the time of each view, the time watched and whether it is a favourite for every file it shows.
With the Stash plugin on, these are sent to the scene on the server, for scenes opened from Stash and for files on this
computer that the server also has. They are shown in the status bar and the overlay (`rating`, `views` and `watch-time`),
and the rating is set with the **Rate Item** action, which has no default key.

| In rsimgv | In Stash |
| --- | --- |
| Rating, one to five stars | Rating, which Stash keeps out of 100: a star is 20 |
| Views, with the time of each | Play count and play history |
| Time watched | Play duration |
| Favourite | A tag named `Favourite` |

**What rsimgv holds is the truth.** Nothing is read back from the server. A rating, a play or time watched that the
server has and rsimgv does not is taken away there the next time the file is sent, and a change made in Stash is
replaced. So keep rsimgv's history the one you care about, and let Stash follow it.

A file is matched to its scene by oshash. If the server has no scene with that hash, the scene with a file of the same
size at the same path is taken. If several scenes share the hash, the one with the file's path is taken, and then the
one with the file's MD5, which needs the whole file to be read. A file the plugin cannot tell apart is left alone.

A file is sent when it is opened, when it is watched, rated or favourited, and every few seconds while it is in the
viewer. A scene has no favourite flag of its own in Stash, so a favourite is sent as a tag named `Favourite`, made in
Stash if the server has none: only that tag is added or taken away, the scene's other tags are left as they are. A
saved filter on that tag in Stash lists the favourites.

The **Export** button in the plugin's settings (or the **Export all data to Stash** action) sends everything at once:
the history of every file rsimgv has watched and every favourite, to the scene that matches each file. Files the
server does not have, and files it cannot tell apart, are left alone and counted in the message at the end, which also
says how many were sent and how many failed. Matching a file reads its ends, as finding its scene always does, so a
large library takes a while; rsimgv stays usable meanwhile.

This needs a Stash version that has play history on scenes. Images have no rating or history sent.

## Tags and performers

A scene's and an image's tags and performers are shown in the viewer's status bar and in the browse view's item
tooltip. The **Edit Tags** and **Edit Performers** actions (no default keys) open a window listing the item's tags
or performers and every one on the server: tick or untick them, or name a new one, and Save gives the item exactly
those on the server, making any it does not have yet. Only those added and taken away are changed on the server.
Performers are picked by name (as tags are), so two performers sharing a name are told apart only by the server.

The same is looked up for a file on this computer that the server also has: when a file is selected or shown, it is
matched to its scene by oshash, as syncing matches it, and its tags, performers, rating, plays and time watched
there fill in what rsimgv does not hold — in the tooltip, the status bar, the rating badge and the overlay.
rsimgv's own records still win where it has any, and nothing is read back into them: the lookup only shows, and
**Edit Tags**/**Edit Performers** on such a file changes those of the scene it matched.

## Titles, properties and cover images

A scene's or image's title is shown for a file on this computer that the server also has, in place of its file name
in the browse view, the playlist's name column and the thumbnail bar — while the folder is still loading and the
titles are being fetched, items simply show their file names, and each one is replaced by its title as it arrives.
The **Toggle Remote Titles** action (no default key) and **Browsing → Items → Show remote titles** in the preferences
turn this off. A title given to an item in the playlist itself still stands over the server's. Files are still sorted
and found by their file names, and by their remote titles too where those were looked up.

Titles and the rest of what the server says of a file are asked for in batches — one request for a folder's worth of
files, gathered as they are shown — and kept in rsimgv's metadata database for a week, so a folder already asked about
shows them at once on later runs, without asking the server again. Anything changed through rsimgv itself, such as a
title edited below, is updated there at once; asking for the item in the viewer always asks the server afresh.

The **Edit Properties** action (no default key) opens a window on the item in front of you — the one the viewer
shows, or the one under the cursor while browsing — with its title, code, details, director (a scene) or photographer
(an image), date, URLs and organized flag, as the server holds them. Saving sends only what changed, to the matching
scene or image, for a file on this computer as for one opened from Stash. Rating is not among them, as what rsimgv
holds of it is the truth and syncing sends it.

A scene's cover image is shown as its thumbnail — in the browse view and the thumbnail bar alike — where no frame
was chosen for the video locally with **Set Current Frame as Thumbnail**; a frame chosen locally is the thumbnail,
as before. Choosing a frame locally also sends it to the server as the scene's cover image, replacing the one it had,
so the two stay in step. Where the scene has no cover, the thumbnail is made from the video as before.

## Talking to Stash over a websocket

The plugin listens for a websocket connection **from** Stash (`ws://127.0.0.1:9876/ws` by default). While
connected, Stash can monitor the connection, run rsimgv's host methods and MCP calls over it (MCP calls go to
rsimgv's built-in MCP server, so they need that server enabled), and is told what the viewer shows. The wire
protocol -- messages, authentication, heartbeats, and the commands rsimgv sends -- is described in
[WEBSOCKET.md](WEBSOCKET.md) in this directory, for whoever implements the Stash side.

The **Open in Stash** action (in the viewer, no default key) sends Stash a command over that connection telling
it to open its page for the media in the viewer, at the viewer's current position for a video: for a scene or
image opened from Stash it names that item, and for a file on this computer it gives the absolute path, size
and oshash for Stash to match itself. If Stash is not connected, the action says so instead of pretending.

The same command runs the other way: Stash can tell rsimgv to open a media file named by absolute path,
oshash or scene/image id, optionally at a timestamp, and rsimgv opens it there and seeks. Whoever connects can
also run host and MCP calls, as above.

## Properties

The properties window of a scene or an image shows everything the server knows of it: its details, ratings and play
history, the files and their fingerprints, markers, captions, addresses and custom fields. Performers, studios, tags,
galleries and groups are listed by name and id.

The fields are read from the server's GraphQL schema, so they follow the version of Stash you run. The API key is
removed from the addresses shown. This needs the server to allow GraphQL introspection, which Stash does.

## Limits

- Files are never changed or deleted on this computer. The rating, plays, time watched and `Favourite` tag of a scene are written to Stash by syncing, replaced with what rsimgv holds; tags, performers and properties are changed on the server only when they are saved through **Edit Tags**, **Edit Performers** or **Edit Properties**, and a scene's cover image is replaced when a thumbnail frame is chosen locally.
- A file on this computer is matched to its scene, not its image, for titles, tags, performers, properties and covers, as syncing matches it: an image opened from Stash itself has all of them.
- Videos not on this computer are played from the server directly. `ffmpeg` and `ffprobe` also read them there to
  make thumbnails, so a large folder makes many requests the first time.
- **The API key is visible while videos are streamed.** `ffmpeg`, `ffprobe` and the player are given an address with the
  key in it, so other users of this computer can see it in the process list, and error messages may print it. The same
  address is passed to your scripts as the file's path, and goes with a video dragged to another application.
- The window can pause while a long folder is still listing, if you hover over a video to preview it.
- A very large folder, such as **Scenes** in a big library, takes a while to list.
- **Anyone on this computer can connect to the websocket when no token is set**, as with rsimgv's other local
  control surfaces, and then run host methods: set a websocket token if other users share the machine. The
  websocket is plaintext; for a Stash on another machine, tunnel it rather than exposing the port.
- Images are copied to `~/.cache/rsimgv/vfs` when their details are read.
