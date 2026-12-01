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

## Properties

The properties window of a scene or an image shows everything the server knows of it: its details, ratings and play
history, the files and their fingerprints, markers, captions, addresses and custom fields. Performers, studios, tags,
galleries and groups are listed by name and id.

The fields are read from the server's GraphQL schema, so they follow the version of Stash you run. The API key is
removed from the addresses shown. This needs the server to allow GraphQL introspection, which Stash does.

## Limits

- Read only: nothing in Stash is changed or deleted.
- Videos not on this computer are played from the server directly. `ffmpeg` and `ffprobe` also read them there to
  make thumbnails, so a large folder makes many requests the first time.
- **The API key is visible while videos are streamed.** `ffmpeg`, `ffprobe` and the player are given an address with the
  key in it, so other users of this computer can see it in the process list, and error messages may print it. The same
  address is passed to your scripts as the file's path, and goes with a video dragged to another application.
- The window can pause while a long folder is still listing, if you hover over a video to preview it.
- A very large folder, such as **Scenes** in a big library, takes a while to list.
- Images are copied to `~/.cache/rsimgv/vfs` when their details are read.
