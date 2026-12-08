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
| Sync ratings and play history | on | See below. |
| Check the server every (seconds) | 30 | How often the item in the viewer is looked up again. 0 turns it off. |

## What is listed

```
stash:///
  Scenes/                  every scene
  Images/                  every image
  Galleries/<title> [id]/  the gallery's images
  Performers/<name> [id]/  the performer's scenes and images
  Studios/<name> [id]/     the studio's own scenes and images
  Tags/<name> [id]/        the scenes and images with the tag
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

## Ratings and play history

rsimgv keeps a rating, the time of each view and the time watched for every file it shows. With the Stash plugin on,
these are kept in step with the scene on the server, for scenes opened from Stash and for files on this computer that
the server also has. They are shown in the status bar and the overlay (`rating`, `views` and `watch-time`), and the
rating is set with the **Rate Item** action, which has no default key.

| In rsimgv | In Stash |
| --- | --- |
| Rating, one to five stars | Rating, which Stash keeps out of 100: a star is 20 |
| Views, with the time of each | Play count and play history |
| Time watched | Play duration |

A file is matched to its scene by oshash. If the server has no scene with that hash, the scene with a file of the same
size at the same path is taken. If several scenes share the hash, the one with the file's path is taken, and then the
one with the file's MD5, which needs the whole file to be read. A file the plugin cannot tell apart is left alone.

The two sides are compared when a file is opened, when it is watched or rated, and every few seconds while it is in the
viewer. A change made on one side reaches the other. A play added on either side is on both, and a play taken away on
one is taken away on the other. The time watched adds up what each side gained. If both sides gave a scene a different
rating since they last agreed, the server's is kept. What they last agreed on is in `sync.json` beside the plugin's
`config.json`.

This needs a Stash version that has play history on scenes. Images have no rating or history kept in step.

## Properties

The properties window of a scene or an image shows everything the server knows of it: its details, ratings and play
history, the files and their fingerprints, markers, captions, addresses and custom fields. Performers, studios, tags,
galleries and groups are listed by name and id.

The fields are read from the server's GraphQL schema, so they follow the version of Stash you run. The API key is
removed from the addresses shown. This needs the server to allow GraphQL introspection, which Stash does.

## Limits

- Files are never changed or deleted. The rating, plays and time watched of a scene are the only things written to Stash.
- Videos not on this computer are played from the server directly. `ffmpeg` and `ffprobe` also read them there to
  make thumbnails, so a large folder makes many requests the first time.
- **The API key is visible while videos are streamed.** `ffmpeg`, `ffprobe` and the player are given an address with the
  key in it, so other users of this computer can see it in the process list, and error messages may print it. The same
  address is passed to your scripts as the file's path, and goes with a video dragged to another application.
- The window can pause while a long folder is still listing, if you hover over a video to preview it.
- A very large folder, such as **Scenes** in a big library, takes a while to list.
- Images are copied to `~/.cache/rsimgv/vfs` when their details are read.
