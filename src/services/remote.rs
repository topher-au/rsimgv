//! The IPC methods, run on the GTK thread against the window. Each takes JSON parameters and returns JSON.
//!
//! A "path" parameter takes a local path or a URI such as sftp://host/folder; results give local files as paths and
//! everything else as URIs.
//!
//!   actions.list    {}                       -> {"actions": [{"name", "label", "description", "scope", "contexts", "icon", "defaults",
//!                                                "value", "target"}, ...]}
//!                   value is null unless the action takes a number from actions.run: {"label", "unit", "min", "max",
//!                   "step", "default"}, with the unit seconds, percent, times, degrees or frames. target is null unless
//!                   it takes a target: {"label", "default", "choices": [{"name", "label"}, ...]}.
//!   actions.run     {"name", "value"?, "target"?} -> {}   value and target are passed to an action that takes them
//!                   win.notify takes {"message", "level"?, "seconds"?} instead: it shows the message over the window
//!                   (level is info, success, warning, error or plain; seconds is 4 by default).
//!   window.info     {}                       -> {"current_path", "selected_file", "show_sidebar", "playlist_shown"}
//!   window.set_show_sidebar {"show"}         -> {}
//!   window.set_playlist_shown {"show"}       -> {}
//!   tabs.list       {}                       -> {"tabs": [{"id", "index", "path", "active"}, ...]}
//!   tabs.current    {}                       -> {"id", "index"}   both null when no tab is open
//!   tabs.open       {"path", "activate"?}    -> {"id", "index"}   activate defaults to false
//!   tabs.activate   {"index"} or {"id"}     -> {}
//!   tabs.close      {"index"}                -> {}
//!   tabs.files      {"tab"}                  -> {"files": [{"name", "path", "is_dir"}, ...]}
//!   tabs.select     {"tab", "file"}          -> {"selected": name}   file is a name or a path
//!   bookmarks.add   {"path", "name"?}        -> {}          name defaults to the folder's own
//!   bookmarks.remove {"path"}                -> {}
//!   bookmarks.list  {}                       -> {"bookmarks": [{"name", "path"}, ...]}
//!   navigate.back   {"n"?}                   -> {"moved"}   n defaults to 1
//!   navigate.forward {"n"?}                  -> {"moved"}
//!   navigate.up     {"n"?}                   -> {"moved"}   stops at the root
//!   navigate.to     {"path"}                 -> {}
//!   navigate.next   {}                       -> {"path"}   the next folder in tree order, or null at the end
//!   navigate.previous {}                     -> {"path"}   the previous folder in tree order, or null at the start
//!   navigate.next_media {}                   -> {"path"}   the next folder with a picture or video, or null
//!   navigate.previous_media {}               -> {"path"}   the previous folder with a picture or video, or null
//!   files.list      {"path"?}                -> {"files": {name: {"path", "is_dir", "size", "modified"}, ...}}
//!                   With no path, the selected tab's items, in the order the tab shows them. With a path, the
//!                   folder's contents from disk, including hidden files, sorted by name.
//!   files.select    {"file"}                 -> {"selected": name}   in the selected tab
//!   files.select_index {"index"}             -> {"selected": name}   negative counts from the end
//!   files.selected  {}                       -> {"name", "index"}   of the selected tab; null when nothing is selected
//!   files.marked    {}                       -> {"paths": [...]}   the items marked in the selected tab, in tab order
//!   files.search    {"query", "path"?, "recursive"?, "limit"?}
//!                                            -> {"path", "total", "files": [{"name", "path", "is_dir", "size", "modified"}, ...],
//!                                                "truncated", "metadata_pending"}
//!                   Finds the items of a folder (the one shown, by default; with its subfolders if recursive) that
//!                   match the search bar's query: keywords, "phrases", and comparisons such as size>10M,
//!                   duration>1:30, width>=1920 or type=video/mp4. total counts all matches and files holds the
//!                   first limit (100 by default, at most 1000), sorted by path. Hidden files are left out. Width,
//!                   height, fps and duration are known only for files whose metadata rsimgv has read: the others
//!                   are asked for and counted in metadata_pending, and match again when the search is repeated.
//!                   The search stops after 20000 items and says so in truncated.
//!   playlist.get    {}                       -> {"total", "current", "shuffled", "items": [{"path", "title", "played", "duration"}, ...]}
//!                   The playlist in the order it plays in. current is the position of the item it is on, or null.
//!   playlist.replace {"paths", "current"?}    -> {"total", "current", "changed"}
//!                   Makes the playlist the paths given, in one change, with current (an index into paths)
//!                   as the item it is on. Where it already holds those items, in that order, they are left
//!                   as they are and only current is aligned. changed says whether the items changed.
//!   view.screenshot {"format"?, "quality"?, "max_size"?, "crop"?}
//!                                            -> {"format", "mime_type", "width", "height", "source_width", "source_height", "data"}
//!                   The picture or video frame the viewer shows, as base64-encoded PNG at its own size unless asked
//!                   otherwise. format is png or jpeg; quality (1 to 100, 85 by default) applies to jpeg; max_size limits the longest side, never enlarging; crop is {"x", "y", "width", "height"}
//!                   as fractions (0 to 1) of the full picture, made before max_size. width and height are those of
//!                   the result and source_width and source_height those of the picture before cropping.
//!   view.screenshot_full {"format"?, "quality"?, "max_size"?} -> as view.screenshot
//!                   The picture or video frame whole, with none of the viewer's filters applied (no crop,
//!                   scale, pan, turn or mirror, zoom or interpolation): for a picture the picture as the file
//!                   has it, for a video the frame as decoded and turned upright. jpeg is the default format here.
//!   view.screenshot_cropped {"bounds", "format"?, "quality"?, "max_size"?} -> as view.screenshot, plus "bounds"
//!                   The whole picture cropped to bounds, {"top", "right", "bottom", "left"} (or the fields, or
//!                   [top, right, bottom, left]) as the pixels cropped from each side of the whole picture:
//!                   the part kept is the width less left and right, by the height less top and bottom, made
//!                   before max_size. The answer's bounds are those kept.
//!   view.set_crop_bounds {"top", "right", "bottom", "left"} or {"bounds": [top, right, bottom, left]}
//!                                            -> {"bounds", "source_width", "source_height"}
//!                   Crops the video shown by exactly those amounts from each side, in pixels of the video turned
//!                   upright, and keeps the crop with the file. The kept rectangle's edges are rounded to even
//!                   pixels, as the crop filter needs. Fails when the viewer is closed or shows a picture.
//!   view.screenshots_at {"timestamps", "format"?, "quality"?, "max_size"?}
//!                                            -> {"screenshots": [{"timestamp", "actual_timestamp", "format", "mime_type", "width", "height",
//!                                                "source_width", "source_height", "data"} or {"timestamp", "error"}, ...], "total"}
//!                   The video shown captured at each timestamp (seconds from its start, at most 12), on a
//!                   separate player, so the video in the viewer is not seeked or paused: each frame is the
//!                   whole frame as decoded and turned upright, with none of the viewer's filters applied,
//!                   encoded as view.screenshot_full encodes. A timestamp past the end captures the last
//!                   frame; one whose frame cannot be captured gives its error in its place.
//!   view.info       {}                       -> {"directory", "filename", "position", "duration", "width", "height",
//!                                                "fps", "speed", "mime_type", "favourite", "playing", "volume", "muted", "repeat",
//!                                                "slideshow", "rotation", "mirrored", "zoom", "fit", "scale"}
//!                   The item the viewer shows, at its own size in pixels. position and duration are in seconds,
//!                   fps is frames per second, and speed is a multiple of normal. The playback values are null for
//!                   a picture; duration, fps and speed are null when a video does not report them yet.
//!
//!   messages.show  {"text", "level"?, "position"?, "persistent"?, "seconds"?, "dismissible"?} -> {"id"}
//!                   Shows a message over the window. level is info (the default), success, warning, error or plain,
//!                   which is bare text. position is top-left, top-center, top-right, bottom-left, bottom-center (the
//!                   default) or bottom-right. A message goes away by itself after seconds (4 by default), unless
//!                   persistent is true, when it stays until it is dismissed. dismissible puts a close button on it,
//!                   which a persistent message has unless it is false.
//!   messages.update {"id", "text"}           -> {}   changes the text of a message still up
//!   messages.dismiss {"id"}                  -> {}   takes a message down; with no id, every message
//!   thumbnails.get {"paths", "max_size"?, "format"?, "quality"?}
//!                                            -> {"thumbnails": [{"path", "size", "format", "mime_type", "width", "height", "data"}, ...]}
//!                   The still thumbnail of each file, as base64-encoded PNG unless format (png or jpeg) and
//!                   quality (1 to 100) say otherwise, from the thumbnails rsimgv has
//!                   already made for it: the largest at most max_size pixels across (default 256).
//!                   "size" is the pixels of the thumbnail given. "data" is null for a file with no thumbnail yet,
//!                   which the window makes when it shows the file. The thumbnails are read from the disk cache,
//!                   so none are given while the thumbnail cache is turned off.
//!   metadata.get {"paths"}                   -> {"metadata": [{"path", "name", "is_dir", "size", "modified", "mime_type",
//!                                                "media", "media_pending", "favourite"}, ...]}
//!                   Each file's metadata, in the order of paths. size is in bytes for a file, and modified is in seconds
//!                   since the Unix epoch. media holds a picture's or video's width, height, duration (seconds), frame_rate,
//!                   codec, audio_codec and bit_rate, from what the app has read of it; it is null for a
//!                   folder or other file. A picture or video not read yet is queued, so media is null and media_pending is
//!                   true until a later request finds it. A path that does not exist gives {"path", "error": "no_such_file"}.
//!   favourites.list {}                       -> {"total", "paths": [...]}   every favourite, in the order they were made
//!   favourites.get  {"paths"}                -> {"favourites": [{"path", "favourite"}, ...]}   in the order of paths
//!   favourites.set  {"path" or "paths", "favourite"?} -> {"favourites": [{"path", "favourite"}, ...]}
//!                   Makes each file a favourite (true) or takes it back (false); with no favourite, each is toggled.
//!                   A file in the favourites: folder is the favourite it stands for. The answer is the state afterwards.
//!   files.state     {"path"}                 -> {"path", "hash", "values"}
//!                   The state saved for a file, such as where a video was left, by the file's content hash. values holds
//!                   the keys as saved. A file with no state yet gives {}.
//!   files.set_state {"path", "values"}       -> {"path", "hash", "values"}
//!                   Sets each key in values, or removes it when the value is null, and gives the state afterwards.
//!   files.reset_state {"path", "keys"?}      -> {"path", "hash", "values"}
//!                   Removes each key, or the whole state with no keys, and gives the state afterwards.
//!   history.get     {"path"}                 -> {"path", "hash", "rating", "views", "watched_seconds", "plays", "heat", "heat_part_seconds"}
//!                   What rsimgv keeps of how a file has been watched, by the file's content hash. rating is from 1 to 100,
//!                   or null for a file that is not rated. views counts the times the file was watched long enough to count,
//!                   watched_seconds is the time spent watching it, and plays lists when each view was, in seconds since the
//!                   Unix epoch, oldest first. A file never watched gives 0, 0 and [].
//!                   heat is for a video: the seconds of video played in each part of its length, first part first, or []
//!                   when none is recorded, and heat_part_seconds is how long each part is, from 5 to 30 seconds. A part
//!                   only gets time from a visit that watched at least a quarter of it, at any speed. It is not changed by
//!                   history.set.
//!   history.set     {"path", "rating"?, "views"?, "watched_seconds"?, "plays"?} -> the same as history.get
//!                   Sets what is given and leaves the rest. A null rating takes the rating away. Setting views,
//!                   watched_seconds or plays replaces the file's whole history, the one not given keeping its value.
//!   history.list    {}                       -> {"history": [{"path", "hash", "rating", "views", "watched_seconds", "plays"}, ...]}
//!   view.refresh_metadata {"path", "metadata": {"title", "tags", "performers", "rating"}} -> {}
//!                   Shows what another system now says of the file at path everywhere it is shown: its title,
//!                   tags, performers and rating in the browse views, its title in the playlist and thumbnail
//!                   bar, and all of the item in the viewer, filled in again.
//!   view.seek_to    {"seconds"}              -> {"position"}
//!                   Goes to an absolute position in the video in the viewer, in seconds from its start
//!                   (clamped to the video), unlike the video.seek action, which moves by seconds from the
//!                   current position. position is where it lands, in seconds. Fails when the viewer is
//!                   closed or shows a picture.
//!                   The history of every file that has been watched, at the path it was last seen at, newest first.
//!                   A file that was rated but never watched is not in it, as it has no path on record.
//!   settings.list   {}                       -> {"settings": {key: value, ...}}
//!                   Every application setting, by its dotted name, at its current value.
//!   settings.get    {"key"}                  -> {"key", "value"}
//!   settings.set    {"key", "value"}         -> {"key", "value"}   a null value resets the setting to its default
//!   settings.update {"values"}               -> {"settings": {key: value, ...}}   sets or resets each setting
//!   settings.reset  {"keys"?}                -> {}   resets these settings, or every setting with no keys
//!   settings.describe {}                     -> {"settings": [{"key", "type", "description", "default", "value"}, ...]}
//!
//! "tab" in tabs.files and tabs.select is a tab id, or "current" for the selected tab. "index" is a tab's
//! position, counted from 0 in tab order.

use std::time::UNIX_EPOCH;

use glib::variant::ToVariant;
use gtk::{gio, glib};
use gtk::prelude::*;
use serde_json::{json, Map, Value};
use serde_yaml_ng::{Mapping, Value as YamlValue};

use crate::vfs::{self, Location, Metadata};
use crate::fs::metadata::{MediaInfo, MediaMetadata};
use crate::fs::thumbnail;
use crate::settings::{app_settings, Settings};
use crate::storage::bookmarks;
use crate::storage::favourites::{is_favourite, Favourites};
use crate::storage::file_settings::FileSettings;
use crate::storage::watch_history::WatchHistory;
use crate::mpv::CropRect;
use crate::services::image_encode::{self, Format, Options, PixelBounds};
use crate::services::ipc::{Call as IpcCall, Error};
use crate::keybindings::actions::{
    all, find, renamed_from, target_info, value_info, Scope, DEFAULT_NOTIFICATION_SECONDS, NOTIFICATION_LEVELS,
};
use crate::keybindings::actions::Unit;
use crate::search::query::{self, Facts};
use crate::ui::{Call, Level, Message, Window};
use crate::ui::message_overlay::Position;

pub fn handle(window: &Window, method: &str, params: &Value) -> Result<Value, Error> {
    match method {
        "actions.list" => {
            let actions: Vec<Value> = all()
                .iter()
                .map(|action| {
                    json!({
                        "name": action.name,
                        "label": action.label,
                        "description": action.description,
                        "scope": action.default_context().id(),
                        "contexts": action.contexts().iter().map(|scope| scope.id()).collect::<Vec<_>>(),
                        "icon": action.icon,
                        "group": action.group(),
                        "defaults": action.defaults.iter().map(|key| key.chord).collect::<Vec<_>>(),
                        "default_bindings": action.defaults.iter().map(|key| json!({
                            "key": key.chord,
                            "context": key.context.unwrap_or(action.default_context()).id(),
                            "target": key.target,
                            "value": key.value,
                        })).collect::<Vec<_>>(),
                        "value": value_info(action.name).map(|info| json!({
                            "label": info.label,
                            "unit": unit_name(info.unit),
                            "min": info.min,
                            "max": info.max,
                            "step": info.step,
                            "default": info.default,
                        })),
                        "target": target_info(action.name).map(|info| json!({
                            "label": info.label,
                            "default": info.default,
                            "choices": info.choices.iter().map(|(name, label)| json!({"name": name, "label": label})).collect::<Vec<_>>(),
                        })),
                    })
                })
                .collect();
            Ok(json!({"actions": actions}))
        }
        "actions.run" => {
            let name = text_param(params, "name")?;
            // A name from the earlier catalogue still runs the action it became.
            let current = renamed_from(name).map_or(name, |renamed| renamed.new);
            if find(current).is_none() {
                return Err(Error::new("unknown_action", format!("no action named {name}")));
            }
            if name.starts_with("plugin.") {
                return crate::plugins::invoke_action_sync(
                    name,
                    window,
                    std::time::Duration::from_secs(120),
                )
                .map_err(|err| Error::new("plugin_error", err));
            }
            if find(name).is_some_and(|action| action.takes_notification()) {
                let message = text_param(params, "message")?;
                let level = optional_text(params, "level")?.unwrap_or("info");
                if !NOTIFICATION_LEVELS.contains(&level) {
                    return Err(Error::new("invalid_params", format!("no level named {level}")));
                }
                let seconds = match params.get("seconds").filter(|seconds| !seconds.is_null()) {
                    None => DEFAULT_NOTIFICATION_SECONDS,
                    Some(seconds) => seconds
                        .as_f64()
                        .filter(|seconds| *seconds > 0.0)
                        .ok_or_else(|| Error::new("invalid_params", "the parameter seconds must be a number above 0"))?,
                };
                window.show_notification(message, level, seconds);
                return Ok(json!({}));
            }
            let value = params.get("value").and_then(Value::as_f64);
            let target = optional_text(params, "target")?;
            if let Some(target) = target {
                let takes_target = target_info(current).is_some_and(|info| info.has(target));
                if !takes_target {
                    return Err(Error::new("invalid_params", format!("{name} does not take the target {target}")));
                }
            }
            // The context an action that acts by context acts in, if the caller names one; else where the focus is.
            let context = match optional_text(params, "context")? {
                None => None,
                Some(id) => match Scope::from_id(id) {
                    Some(context) if find(current).is_some_and(|action| action.contexts().contains(&context)) => Some(context),
                    _ => return Err(Error::new("invalid_params", format!("{name} cannot act in the context {id}"))),
                },
            };
            if window.run_action_in(name, Call { value, target, context }) {
                Ok(json!({}))
            } else {
                Err(Error::new("not_run", format!("the window did not run {name}")))
            }
        }
        "view.info" => {
            let Some(item) = window.viewer_item() else {
                return Err(Error::new("no_media", "the viewer is not open"));
            };
            let playback = item.playback.as_ref();
            Ok(json!({
                "directory": item.path.parent().map(|dir| dir.to_stored()),
                "filename": item.path.file_name().map(|name| name.to_string_lossy().into_owned()),
                "position": playback.map(|playback| playback.position),
                "duration": playback.and_then(|playback| playback.duration),
                "width": item.width,
                "height": item.height,
                "fps": playback.and_then(|playback| playback.fps),
                "speed": playback.and_then(|playback| playback.speed),
                "mime_type": mime_type(&item.path),
                "favourite": is_favourite(&item.path),
                "playing": item.state.playing,
                "volume": item.state.volume,
                "muted": item.state.muted,
                "repeat": item.state.repeat,
                "slideshow": item.state.slideshow,
                "rotation": item.state.rotation,
                "mirrored": item.state.mirrored,
                "zoom": item.state.zoom,
                "fit": item.state.fit,
                "scale": item.state.scale,
            }))
        }
        "view.screenshot" => {
            let options = Options::from_params(params)?;
            let Some(texture) = window.viewer_screenshot() else {
                return Err(Error::new("no_media", "the viewer is not showing a picture or a video frame"));
            };
            screenshot_result(&texture, &options)
        }
        "view.screenshot_full" => {
            let options = Options::from_params_with_default_format(params, Format::Jpeg)?;
            let Some(texture) = window.viewer_screenshot_full() else {
                return Err(Error::new("no_media", "the viewer is not showing a picture or a video frame"));
            };
            screenshot_result(&texture, &options)
        }
        "view.screenshot_cropped" => {
            let bounds = bounds_param(params)?;
            let options = Options::from_params_with_default_format(params, Format::Jpeg)?.with_pixel_bounds(bounds);
            let Some(texture) = window.viewer_screenshot_full() else {
                return Err(Error::new("no_media", "the viewer is not showing a picture or a video frame"));
            };
            let mut result = screenshot_result(&texture, &options)?;
            result["bounds"] = bounds.json();
            Ok(result)
        }
        "view.set_crop_bounds" => {
            let bounds = bounds_param(params)?;
            if window.viewer_item().is_none() {
                return Err(Error::new("no_media", "the viewer is not open"));
            }
            let Some((width, height)) = window.viewer_source_size() else {
                return Err(Error::new("no_video", "the viewer is not showing a video"));
            };
            let invalid = |message: String| Error::new("invalid_params", message);
            if bounds.top < 0 || bounds.left < 0 || bounds.right < 0 || bounds.bottom < 0 || bounds.left + bounds.right >= width || bounds.top + bounds.bottom >= height {
                return Err(invalid(format!(
                    "the bounds must each be 0 or more pixels cropped from a side and together crop less than the {width} by {height} video"
                )));
            }
            // The crop filter needs even offsets and sizes, so the kept rectangle's edges are rounded down
            // to even pixels and the bounds kept are the amounts those edges crop from each side.
            let (left, top) = (bounds.left & !1, bounds.top & !1);
            let (right_edge, bottom_edge) = ((width - bounds.right) & !1, (height - bounds.bottom) & !1);
            if right_edge - left < 2 || bottom_edge - top < 2 {
                return Err(invalid("the bounds leave too little of the video once rounded to even pixels".to_owned()));
            }
            let applied = PixelBounds { top, right: width - right_edge, bottom: height - bottom_edge, left };
            let rect = CropRect { width: right_edge - left, height: bottom_edge - top, left, top };
            if !window.viewer_set_crop_bounds(rect) {
                return Err(Error::new("no_video", "the viewer is not showing a video"));
            }
            Ok(json!({"bounds": applied.json(), "source_width": width, "source_height": height}))
        }
        "view.screenshots_at" => {
            let timestamps = timestamps_param(params)?;
            let options = Options::from_params_with_default_format(params, Format::Jpeg)?;
            if window.viewer_item().is_none() {
                return Err(Error::new("no_media", "the viewer is not open"));
            }
            if window.viewer_source_size().is_none() {
                return Err(Error::new("no_video", "the viewer is not showing a video"));
            }
            let micros: Vec<i64> = timestamps.iter().map(|seconds| (seconds * 1_000_000.0) as i64).collect();
            let Some(captures) = window.viewer_screenshots_at(&micros) else {
                return Err(Error::new("capture_failed", "the video's frames could not be captured"));
            };
            let screenshots: Vec<Value> = timestamps
                .iter()
                .zip(captures)
                .map(|(requested, capture)| match capture {
                    Some((texture, actual)) => match screenshot_result(&texture, &options) {
                        Ok(mut shot) => {
                            shot["timestamp"] = json!(requested);
                            shot["actual_timestamp"] = actual.map_or(Value::Null, |micros| json!(micros as f64 / 1_000_000.0));
                            shot
                        }
                        Err(err) => json!({"timestamp": requested, "error": err.message}),
                    },
                    None => json!({"timestamp": requested, "error": "no frame could be captured at this timestamp"}),
                })
                .collect();
            Ok(json!({"screenshots": screenshots, "total": screenshots.len()}))
        }
        "upscaled.path" => {
            let original = match optional_text(params, "path")? {
                Some(path) => location(path),
                None => window
                    .viewer_item()
                    .map(|item| item.path)
                    .ok_or_else(|| Error::new("no_media", "the viewer is not open"))?,
            };
            let copy = crate::storage::upscaled::path_for(&original)
                .map_err(|err| Error::new("unreadable", format!("cannot read {}: {err}", original.display())))?;
            Ok(json!({"path": copy.to_string_lossy(), "exists": copy.is_file()}))
        }
        "view.reload" => {
            window.reload_viewer();
            Ok(json!({}))
        }
        "view.refresh_metadata" => {
            let location = location_param(params, "path")?;
            let metadata = params
                .get("metadata")
                .and_then(Value::as_object)
                .ok_or_else(|| Error::new("invalid_params", "the parameter metadata must be an object"))?;
            let wrong = |field: &str| Error::new("invalid_params", format!("metadata.{field} has the wrong shape"));
            let title = match metadata.get("title") {
                None | Some(Value::Null) => None,
                Some(Value::String(title)) => Some(title.clone()),
                Some(_) => return Err(wrong("title")),
            };
            let names = |field: &str| -> Result<Vec<String>, Error> {
                match metadata.get(field) {
                    None | Some(Value::Null) => Ok(Vec::new()),
                    Some(Value::Array(items)) => items
                        .iter()
                        .map(|item| item.as_str().map(str::to_owned).ok_or_else(|| wrong(field)))
                        .collect(),
                    Some(_) => Err(wrong(field)),
                }
            };
            let rating = match metadata.get("rating") {
                None | Some(Value::Null) => None,
                Some(value) => Some(
                    value
                        .as_u64()
                        .filter(|rating| *rating <= 100)
                        .ok_or_else(|| wrong("rating"))?
                        .clamp(1, 100) as u8,
                ),
            };
            window.metadata_refreshed(&location, title, names("tags")?, names("performers")?, rating);
            Ok(json!({}))
        }
        "view.seek_to" => {
            let seconds = params
                .get("seconds")
                .and_then(Value::as_f64)
                .filter(|seconds| seconds.is_finite() && *seconds >= 0.0)
                .ok_or_else(|| Error::new("invalid_params", "the parameter seconds must be a number of 0 or more"))?;
            if window.viewer_item().is_none() {
                return Err(Error::new("no_media", "the viewer is not open"));
            }
            window
                .seek_viewer_to((seconds * 1_000_000.0) as i64)
                .map(|target| json!({"position": target as f64 / 1_000_000.0}))
                .ok_or_else(|| Error::new("no_media", "the viewer is not showing a video"))
        }
        "thumbnails.get" => {
            let size = match params.get("max_size").filter(|size| !size.is_null()) {
                None => 256,
                Some(size) => size
                    .as_i64()
                    .filter(|size| (1..=2048).contains(size))
                    .ok_or_else(|| Error::new("invalid_params", "the parameter max_size must be a whole number from 1 to 2048"))?,
            };
            let options = Options::from_params(&json!({
                "format": params.get("format"),
                "quality": params.get("quality"),
            }))?;
            let thumbnails = path_list_param(params)?
                .into_iter()
                .map(|path| match thumbnail::cached_still_png(&location(path), size as i32) {
                    Some((pixels, png)) => {
                        let picture = image_encode::transcode(&png, &options)?;
                        Ok(json!({
                            "path": path,
                            "size": pixels,
                            "format": picture.format.name(),
                            "mime_type": picture.format.mime_type(),
                            "width": picture.width,
                            "height": picture.height,
                            "data": glib::base64_encode(&picture.bytes).as_str(),
                        }))
                    }
                    None => Ok(json!({"path": path, "data": null})),
                })
                .collect::<Result<Vec<Value>, Error>>()?;
            Ok(json!({"thumbnails": thumbnails}))
        }
        "metadata.get" => {
            let metadata: Vec<Value> = path_list_param(params)?.into_iter().map(file_metadata).collect();
            Ok(json!({"metadata": metadata}))
        }
        "favourites.list" => {
            let favourites = favourites_store()?;
            let paths: Vec<String> = favourites
                .all()
                .map_err(|err| Error::new("file_error", format!("could not read the favourites: {err}")))?
                .iter()
                .map(Location::to_stored)
                .collect();
            Ok(json!({"total": paths.len(), "paths": paths}))
        }
        "favourites.get" => {
            let favourites: Vec<Value> = path_list_param(params)?
                .into_iter()
                .map(|path| json!({"path": path, "favourite": is_favourite(&location(path))}))
                .collect();
            Ok(json!({"favourites": favourites}))
        }
        "favourites.set" => {
            let paths = match params.get("paths") {
                Some(_) => path_list_param(params)?,
                None => vec![text_param(params, "path")?],
            };
            let wanted = optional_bool(params, "favourite")?;
            let store = favourites_store()?;
            // The whole batch is worked out before any of it is written: each path located, and for a toggle
            // each file's current state read, so nothing is applied from a half-validated request. A file
            // named twice toggles twice, as applying the list in order would: the planned state is tracked
            // here instead of being read back from the store mid-batch.
            let mut planned: Vec<(String, Location, bool)> = Vec::with_capacity(paths.len());
            let mut planned_state: std::collections::HashMap<Location, bool> = std::collections::HashMap::new();
            for path in paths {
                let file = location(path);
                let favourite = match wanted {
                    Some(favourite) => favourite,
                    None => {
                        let current = planned_state.get(&file).copied().unwrap_or_else(|| store.contains(&file).unwrap_or(false));
                        !current
                    }
                };
                planned_state.insert(file.clone(), favourite);
                planned.push((path.to_owned(), file, favourite));
            }
            // One transaction for the lot: either every favourite in the batch is saved or none is.
            let items: Vec<(Location, bool)> = planned.iter().map(|(_, file, favourite)| (file.clone(), *favourite)).collect();
            store
                .set_many(&items)
                .map_err(|err| Error::new("file_error", format!("could not save the favourites: {err}")))?;
            let mut result = Vec::with_capacity(planned.len());
            for (path, file, favourite) in &planned {
                favourite_changed(file, *favourite);
                result.push(json!({"path": path, "favourite": favourite}));
            }
            window.refresh_favourites();
            Ok(json!({"favourites": result}))
        }
        "files.state" | "files.state.get" => {
            let path = text_param(params, "path")?;
            let state = file_state(path)?;
            Ok(state_json(path, &state))
        }
        "files.set_state" | "files.state.set" => {
            let path = text_param(params, "path")?;
            let changes = params
                .get("values")
                .or_else(|| params.get("changes"))
                .and_then(Value::as_object)
                .ok_or_else(|| Error::new("invalid_params", "the parameter values must be an object of file state"))?;
            let mut state = file_state(path)?;
            let changes: Vec<(&str, Option<YamlValue>)> =
                changes.iter().map(|(key, value)| (key.as_str(), (!value.is_null()).then(|| json_to_yaml(value)))).collect();
            state
                .apply(changes)
                .map_err(|err| Error::new("file_error", format!("could not save the state of {path}: {err}")))?;
            Ok(state_json(path, &state))
        }
        "files.reset_state" | "files.state.reset" => {
            let path = text_param(params, "path")?;
            let mut state = file_state(path)?;
            let keys: Vec<String> = match params.get("keys") {
                None | Some(Value::Null) => state.values().keys().filter_map(|key| key.as_str().map(str::to_owned)).collect(),
                Some(Value::String(key)) => vec![key.clone()],
                Some(Value::Array(keys)) => keys
                    .iter()
                    .map(|key| {
                        key.as_str()
                            .map(str::to_owned)
                            .ok_or_else(|| Error::new("invalid_params", "each key must be text"))
                    })
                    .collect::<Result<_, _>>()?,
                Some(_) => return Err(Error::new("invalid_params", "the parameter keys must be a list of settings")),
            };
            let changes: Vec<(&str, Option<YamlValue>)> = keys.iter().map(|key| (key.as_str(), None)).collect();
            state
                .apply(changes)
                .map_err(|err| Error::new("file_error", format!("could not save the state of {path}: {err}")))?;
            Ok(state_json(path, &state))
        }
        "history.get" => history_json(text_param(params, "path")?),
        "history.list" => history_list_json(),
        "history.set" => {
            let path = text_param(params, "path")?;
            set_history(path, params)?;
            window.refresh_favourites();
            history_json(path)
        }
        "settings.list" => Ok(json!({"settings": all_settings_json()})),
        "settings.get" => {
            let settings = app_settings();
            let key = text_param(params, "key")?;
            if !settings.has(key) {
                return Err(no_setting(key));
            }
            Ok(json!({"key": key, "value": variant_json(&settings.value(key))}))
        }
        "settings.set" => {
            let settings = app_settings();
            let key = text_param(params, "key")?;
            let value = params.get("value").cloned().unwrap_or(Value::Null);
            let saved = set_setting(&settings, key, &value)?;
            Ok(json!({"key": key, "value": saved}))
        }
        "settings.update" => {
            let settings = app_settings();
            let values = params
                .get("values")
                .and_then(Value::as_object)
                .ok_or_else(|| Error::new("invalid_params", "the parameter values must be an object of settings"))?;
            // Every key and value is validated (known key, writable over IPC, type and range) before any of
            // them is saved, so an invalid entry anywhere in the batch leaves every setting unchanged.
            let mut prepared = Vec::with_capacity(values.len());
            for (key, value) in values {
                let change = prepare_setting(&settings, key, value)?;
                prepared.push((key.clone(), change));
            }
            // The batch then commits as one write through the settings backend: the file is loaded, merged
            // and saved once, so a failure to save leaves none of the batch applied.
            crate::settings::apply_settings_batch(prepared)
                .map_err(|err| Error::new("invalid_params", err.to_string()))?;
            let mut saved = Map::new();
            for key in values.keys() {
                saved.insert(key.clone(), variant_json(&settings.value(key)));
            }
            Ok(json!({"settings": saved}))
        }
        "settings.reset" => {
            let settings = app_settings();
            let keys: Vec<String> = match params.get("keys") {
                // Resetting everything leaves the remote transport settings alone: IPC may not change them.
                None | Some(Value::Null) => settings.keys().into_iter().filter(|key| !key.starts_with("remote.")).collect(),
                Some(Value::String(key)) => vec![key.clone()],
                Some(Value::Array(keys)) => keys
                    .iter()
                    .map(|key| {
                        key.as_str()
                            .map(str::to_owned)
                            .ok_or_else(|| Error::new("invalid_params", "each key must be text"))
                    })
                    .collect::<Result<_, _>>()?,
                Some(_) => return Err(Error::new("invalid_params", "the parameter keys must be a list of settings")),
            };
            // Every key is checked before any is reset, and the resets then commit as one batch write, so an
            // unknown or forbidden key anywhere in the list leaves every setting unchanged.
            for key in &keys {
                check_ipc_writable(key)?;
            }
            for key in &keys {
                if !settings.has(key) {
                    return Err(no_setting(key));
                }
            }
            let changes: Vec<(String, Option<glib::Variant>)> = keys.into_iter().map(|key| (key, None)).collect();
            crate::settings::apply_settings_batch(changes).map_err(|err| Error::new("invalid_params", err.to_string()))?;
            Ok(json!({}))
        }
        "settings.describe" => {
            let settings = app_settings();
            let settings: Vec<Value> = settings
                .keys()
                .into_iter()
                .map(|key| {
                    json!({
                        "key": key,
                        "type": settings.value_type(&key).map_or_else(String::new, |ty| ty.as_str().to_owned()),
                        "description": settings.description(&key).map_or_else(String::new, |text| text.to_string()),
                        "default": settings.default_value(&key).map_or(Value::Null, |value| variant_json(&value)),
                        "value": variant_json(&settings.value(&key)),
                    })
                })
                .collect();
            Ok(json!({"settings": settings}))
        }
        "window.info" => Ok(json!({
            "current_path": window.current_path().map(|path| path.to_stored()),
            "selected_file": window.selected_file(),
            "show_sidebar": window.show_sidebar(),
            "playlist_shown": window.playlist_shown(),
        })),
        "window.set_show_sidebar" => {
            let shown = bool_param(params, "show")?;
            window.set_show_sidebar(shown);
            Ok(json!({}))
        }
        "window.set_playlist_shown" => {
            let shown = bool_param(params, "show")?;
            window.set_playlist_shown(shown);
            Ok(json!({}))
        }
        "tabs.list" => {
            let tabs: Vec<Value> = window
                .tabs()
                .iter()
                .map(|tab| {
                    json!({
                        "id": tab.id,
                        "index": tab.index,
                        "path": tab.path.as_ref().map(|path| path.to_stored()),
                        "active": tab.active,
                    })
                })
                .collect();
            Ok(json!({"tabs": tabs}))
        }
        "tabs.current" => {
            let index = window.current_index();
            let id = index.and_then(|index| window.tab_id_at(index));
            Ok(json!({"id": id, "index": index}))
        }
        "tabs.open" => {
            let path = &location_param(params, "path")?;
            if !file_facts(path).is_some_and(|(is_dir, _, _)| is_dir) {
                return Err(Error::new("not_a_folder", format!("{} is not a folder", path.display())));
            }
            let activate = params.get("activate").and_then(Value::as_bool).unwrap_or(false);
            let id = window.open_tab_at(path, activate);
            let index = window.tabs().iter().find(|tab| tab.id == id).map_or(0, |tab| tab.index);
            Ok(json!({"id": id, "index": index}))
        }
        "tabs.activate" => {
            let id = if params.get("id").is_some() { id_param(window, params)? } else { index_param(window, params)? };
            window.activate_tab(id);
            Ok(json!({}))
        }
        "tabs.close" => {
            let id = index_param(window, params)?;
            window.close_tab(id);
            Ok(json!({}))
        }
        "tabs.files" => {
            let id = tab_param(window, params)?;
            let files = window.tab_files(id).ok_or_else(|| no_tab(id))?;
            let files: Vec<Value> = files
                .iter()
                .map(|file| json!({"name": file.name, "path": file.path.to_stored(), "is_dir": file.is_dir}))
                .collect();
            Ok(json!({"files": files}))
        }
        "tabs.select" => {
            let id = tab_param(window, params)?;
            let file = text_param(params, "file")?;
            match window.select_in_tab(id, file) {
                Some(name) => Ok(json!({"selected": name})),
                None => Err(Error::new("no_such_file", format!("no item {file} in that tab"))),
            }
        }
        "navigate.back" | "navigate.forward" => {
            let steps = count_param(params, "n")?;
            let forward = method == "navigate.forward";
            let moved = (0..steps).take_while(|_| window.step_history(forward)).count();
            Ok(json!({"moved": moved}))
        }
        "navigate.up" => {
            let levels = count_param(params, "n")?;
            Ok(json!({"moved": window.go_up_levels(levels)}))
        }
        "navigate.next" | "navigate.previous" => {
            let forward = method == "navigate.next";
            let path = window.step_folder(forward).map(|path| path.to_stored());
            Ok(json!({"path": path}))
        }
        "navigate.next_media" | "navigate.previous_media" => {
            let forward = method == "navigate.next_media";
            let path = window.step_media_folder(forward).map(|path| path.to_stored());
            Ok(json!({"path": path}))
        }
        "navigate.to" => {
            let path = &location_param(params, "path")?;
            if window.navigate(path) {
                Ok(json!({}))
            } else {
                Err(Error::new("not_a_folder", format!("{} is not a folder", path.display())))
            }
        }
        "files.list" => {
            let files = match params.get("path") {
                None | Some(Value::Null) => {
                    let id = tab_param(window, &json!({"tab": "current"}))?;
                    let listed = window.tab_files(id).ok_or_else(|| no_tab(id))?;
                    listed.into_iter().map(|file| (file.name, file.path)).collect()
                }
                Some(_) => folder_entries(&location_param(params, "path")?)?,
            };
            let mut map = serde_json::Map::new();
            for (name, path) in files {
                map.insert(name, file_info(&path));
            }
            Ok(json!({"files": map}))
        }
        "files.select" => {
            let id = tab_param(window, &json!({"tab": "current"}))?;
            let file = text_param(params, "file")?;
            match window.select_in_tab(id, file) {
                Some(name) => Ok(json!({"selected": name})),
                None => Err(Error::new("no_such_file", format!("no item {file} in the selected tab"))),
            }
        }
        "files.selected" => Ok(json!({
            "name": window.selected_file(),
            "index": window.selected_position(),
        })),
        "files.marked" => {
            let paths: Vec<String> = window.marked_paths().iter().map(|path| path.to_stored()).collect();
            Ok(json!({"paths": paths}))
        }
        "files.set_marked" => {
            let paths: Vec<Location> = path_list_param(params)?.into_iter().map(location).collect();
            let marked = window.set_marked_paths(&paths);
            Ok(json!({"marked": marked.iter().map(|path| path.to_stored()).collect::<Vec<_>>()}))
        }
        "files.search" => search_files(window, params),
        "playlist.get" => Ok(crate::playlist::with(|playlist| {
            let items: Vec<Value> = playlist
                .order()
                .iter()
                .map(|path| {
                    json!({
                        "path": path.to_stored(),
                        "title": playlist.title(path),
                        "played": playlist.is_played(path),
                        "duration": playlist.duration(path),
                    })
                })
                .collect();
            json!({
                "total": items.len(),
                "current": playlist.current(),
                "shuffled": playlist.is_shuffled(),
                "items": items,
            })
        })),
        "playlist.add" => {
            let paths: Vec<Location> = path_list_param(params)?.into_iter().map(location).collect();
            let added = window.playlist_add(paths);
            Ok(json!({"added": added, "total": crate::playlist::with(|list| list.len())}))
        }
        "playlist.remove" => {
            let paths: Vec<Location> = path_list_param(params)?.into_iter().map(location).collect();
            let removed = window.playlist_remove(&paths);
            Ok(json!({"removed": removed, "total": crate::playlist::with(|list| list.len())}))
        }
        "playlist.replace" => {
            let paths: Vec<Location> = path_list_param(params)?.into_iter().map(location).collect();
            let current = match params.get("current") {
                None | Some(Value::Null) => None,
                Some(value) => {
                    let index = value.as_i64().ok_or_else(|| Error::new("invalid_params", "the parameter current must be a whole number"))?;
                    let index = usize::try_from(index).map_err(|_| Error::new("invalid_params", "the parameter current must be 0 or more"))?;
                    Some(index).filter(|index| *index < paths.len())
                }
            };
            let (total, current, changed) = window.playlist_replace(paths, current);
            Ok(json!({"total": total, "current": current, "changed": changed}))
        }
        "playlist.set_current" => {
            let index = params
                .get("index")
                .and_then(Value::as_i64)
                .ok_or_else(|| Error::new("invalid_params", "the parameter index must be a whole number"))?;
            crate::playlist::with(|list| list.set_current(index as usize));
            Ok(json!({"current": crate::playlist::with(|list| list.current())}))
        }
        "playlist.remove_at" => {
            let index = params
                .get("index")
                .and_then(Value::as_i64)
                .ok_or_else(|| Error::new("invalid_params", "the parameter index must be a whole number"))?;
            let total = crate::playlist::with(|list| list.len());
            let index = if index < 0 { total as i64 + index } else { index };
            let removed = (index >= 0).then(|| window.playlist_remove_at(index as usize)).flatten();
            Ok(json!({
                "removed": removed.is_some(),
                "path": removed.as_ref().map(|path| path.to_stored()),
                "total": crate::playlist::with(|list| list.len()),
            }))
        }
        "playlist.clear" => {
            let removed = window.playlist_clear();
            Ok(json!({"removed": removed, "total": 0}))
        }
        "playlist.load" => {
            let path = location_param(params, "path")?;
            let replace = optional_bool(params, "replace")?.unwrap_or(false);
            match window.playlist_load_file(path.clone(), replace) {
                Ok((loaded, skipped)) => Ok(json!({
                    "loaded": loaded,
                    "skipped": skipped,
                    "total": crate::playlist::with(|list| list.len()),
                    "path": path.to_stored(),
                })),
                Err(err) => Err(Error::new("file_error", err)),
            }
        }
        "playlist.save" => {
            let path = location_param(params, "path")?;
            match window.save_playlist_to(path) {
                Ok(saved) => Ok(json!({
                    "path": saved.to_stored(),
                    "total": crate::playlist::with(|list| list.len()),
                })),
                Err(err) => Err(Error::new("file_error", err)),
            }
        }
        "files.select_index" => {
            let index = params
                .get("index")
                .and_then(Value::as_i64)
                .ok_or_else(|| Error::new("invalid_params", "the parameter index must be a whole number"))?;
            match window.select_at_index(index) {
                Some(name) => Ok(json!({"selected": name})),
                None => Err(Error::new("no_such_file", format!("no item at index {index}"))),
            }
        }
        "bookmarks.add" => {
            let path = &location_param(params, "path")?;
            let name = match params.get("name") {
                None | Some(Value::Null) => None,
                Some(_) => Some(text_param(params, "name")?.to_owned()),
            };
            window.add_bookmark(path, name);
            Ok(json!({}))
        }
        "bookmarks.list" => {
            let bookmarks = bookmarks::with(|list| {
                list.iter()
                    .map(|bookmark| json!({"name": bookmark.name, "path": bookmark.path.to_stored()}))
                    .collect::<Vec<Value>>()
            });
            Ok(json!({"bookmarks": bookmarks}))
        }
        "messages.show" => {
            let mut message = if optional_bool(params, "persistent")?.unwrap_or(false) {
                Message::persistent(text_param(params, "text")?)
            } else {
                Message::notification(text_param(params, "text")?)
            };
            if let Some(name) = optional_text(params, "level")? {
                message = message.level(Level::from_name(name).ok_or_else(|| Error::new("invalid_params", format!("no level named {name}")))?);
            }
            if let Some(name) = optional_text(params, "position")? {
                message = message.at(Position::from_name(name).ok_or_else(|| Error::new("invalid_params", format!("no position named {name}")))?);
            }
            if let Some(seconds) = params.get("seconds").filter(|seconds| !seconds.is_null()) {
                let seconds = seconds
                    .as_f64()
                    .filter(|seconds| seconds.is_finite() && *seconds > 0.0)
                    .ok_or_else(|| Error::new("invalid_params", "the parameter seconds must be a number above 0"))?;
                message = message.lasting(std::time::Duration::from_secs_f64(seconds));
            }
            if let Some(dismissible) = optional_bool(params, "dismissible")? {
                message = message.dismissible(dismissible);
            }
            Ok(json!({"id": window.messages().show(message)}))
        }
        "messages.update" => {
            let id = message_id(params)?;
            if window.messages().update(id, text_param(params, "text")?) {
                Ok(json!({}))
            } else {
                Err(no_message(id))
            }
        }
        "messages.dismiss" => {
            if params.get("id").is_none_or(Value::is_null) {
                window.messages().dismiss_all();
                return Ok(json!({}));
            }
            let id = message_id(params)?;
            if window.messages().dismiss(id) {
                Ok(json!({}))
            } else {
                Err(no_message(id))
            }
        }
        "bookmarks.remove" => {
            let path = &location_param(params, "path")?;
            window.remove_bookmark(path);
            Ok(json!({}))
        }
        "plugins.list" => Ok(crate::plugins::list()),
        "plugins.settings" => {
            let id = text_param(params, "id")?;
            let settings: Vec<Value> = crate::plugins::plugin_settings(id)
                .into_iter()
                .map(|setting| {
                    json!({
                        "key": setting.key,
                        "label": setting.label,
                        "description": setting.description,
                        "kind": setting.kind,
                        "default": setting.default,
                        "choices": setting.choices,
                        "min": setting.min,
                        "max": setting.max,
                        "action": setting.action,
                        "button_label": setting.button_label,
                    })
                })
                .collect();
            Ok(json!({"settings": settings, "values": crate::plugins::plugin_config(id)}))
        }
        "plugins.set-setting" => {
            let id = text_param(params, "id")?.to_owned();
            let key = text_param(params, "key")?.to_owned();
            let value = params.get("value").cloned().unwrap_or(Value::Null);
            crate::plugins::set_plugin_setting(&id, &key, value)
                .map_err(|err| Error::new("plugin_error", err))?;
            Ok(json!({}))
        }
        "plugins.reload" => {
            let id = optional_text(params, "id")?;
            crate::plugins::reload(id).map_err(|err| Error::new("plugin_error", err))?;
            Ok(json!({}))
        }
        _ => Err(Error::new("unknown_method", format!("no method named {method}"))),
    }
}

/// What a `files.list` asked for, taken on the GTK thread before the listing runs on a worker: the selected
/// tab's items as they stand, or a folder to list from disk.
enum ListPreparation {
    Files(Vec<(String, Location)>),
    Folder(Location),
}

/// What a `files.search` asked for, validated on the GTK thread before the walk runs on a worker.
struct SearchPreparation {
    root: Location,
    tokens: Vec<query::Token>,
    recursive: bool,
    limit: usize,
}

/// One file of a `metadata.get`, as a worker read it: the facts the media lookup on the GTK thread needs.
struct MetadataSnapshot {
    path: String,
    file: Location,
    facts: Option<(bool, u64, Option<f64>)>,
    mime: Option<String>,
    favourite: bool,
}

/// Carries out one IPC `call` from the transports, here on the GTK thread this is called from. The read-heavy
/// methods — `files.list`, `files.search`, `files.state`, `metadata.get`, `thumbnails.get`, `upscaled.path`,
/// `history.get` — are prepared here (parameters validated, providers loaded, what only the window knows
/// snapshot) and computed on a worker thread by `spawn_reply` and its siblings; everything else runs here
/// through `handle`, as it does for a plugin's `host.call`. The call is answered exactly once, by whichever
/// thread finishes it: a transport that timed out meanwhile has dropped its receiver, so a late answer goes
/// nowhere, and a call found cancelled before its work starts is dropped without running at all — the
/// deadline the transport stamps is the `cancelled` flag on the call, checked here and again in the worker.
pub fn dispatch(window: Window, call: IpcCall) {
    if call.is_cancelled() {
        return;
    }
    let method = call.method.clone();
    match method.as_str() {
        "files.list" => {
            let prepared = (|| {
                match call.params.get("path") {
                    None | Some(Value::Null) => {
                        let id = tab_param(&window, &json!({"tab": "current"}))?;
                        let listed = window.tab_files(id).ok_or_else(|| no_tab(id))?;
                        Ok(ListPreparation::Files(listed.into_iter().map(|file| (file.name, file.path)).collect()))
                    }
                    Some(_) => Ok(ListPreparation::Folder(location_param(&call.params, "path")?)),
                }
            })();
            match prepared {
                Err(err) => call.respond(Err(err)),
                Ok(prepared) => spawn_reply(call, move || {
                    let files = match prepared {
                        ListPreparation::Files(files) => files,
                        ListPreparation::Folder(folder) => folder_entries_blocking(&folder)?,
                    };
                    let mut map = serde_json::Map::new();
                    for (name, path) in files {
                        map.insert(name, file_info_blocking(&path));
                    }
                    Ok(json!({"files": map}))
                }),
            }
        }
        "files.search" => {
            let prepared = (|| {
                let text = text_param(&call.params, "query")?;
                let tokens = query::parse(text);
                if tokens.is_empty() {
                    return Err(Error::new("invalid_params", "the parameter query must not be empty"));
                }
                let recursive = optional_bool(&call.params, "recursive")?.unwrap_or(false);
                let limit = match call.params.get("limit").filter(|limit| !limit.is_null()) {
                    None => SEARCH_DEFAULT_LIMIT,
                    Some(limit) => limit
                        .as_u64()
                        .filter(|limit| (1..=SEARCH_MAX_LIMIT as u64).contains(limit))
                        .ok_or_else(|| {
                            Error::new("invalid_params", format!("the parameter limit must be a whole number from 1 to {SEARCH_MAX_LIMIT}"))
                        })? as usize,
                };
                let root = match optional_text(&call.params, "path")? {
                    Some(path) => location(path),
                    None => window.current_path().ok_or_else(|| Error::new("no_folder", "no folder is shown"))?,
                };
                if !file_facts(&root).is_some_and(|(is_dir, _, _)| is_dir) {
                    return Err(Error::new("not_a_folder", format!("{} is not a folder", root.display())));
                }
                Ok(SearchPreparation { root, tokens, recursive, limit })
            })();
            match prepared {
                Err(err) => call.respond(Err(err)),
                Ok(prepared) => {
                    // The walk runs on a worker; matching the walked items against the query runs here,
                    // where the media metadata is, then the matched items' facts on a worker again.
                    glib::spawn_future_local(async move {
                        if call.is_cancelled() {
                            return;
                        }
                        let SearchPreparation { root, tokens, recursive, limit } = prepared;
                        let walked = gio::spawn_blocking(move || walk_search(root.clone(), recursive)).await.ok();
                        let Some((root, scanned, truncated)) = walked else {
                            call.respond(Err(worker_failed()));
                            return;
                        };
                        let needs_metadata = tokens.iter().any(query::Token::needs_metadata);
                        let media_info = MediaInfo::shared();
                        let mut pending = 0usize;
                        let mut matches: Vec<Location> = Vec::new();
                        for entry in &scanned {
                            let mut facts = Facts {
                                name: entry.name.clone(),
                                content_type: entry.mime.clone(),
                                size: if entry.is_dir { 0 } else { entry.size },
                                modified: entry.modified,
                                ..Facts::default()
                            };
                            let picture_or_video = entry.mime.starts_with("image/") || entry.mime.starts_with("video/");
                            if needs_metadata && !entry.is_dir && picture_or_video {
                                match media_info.get(&entry.path, entry.modified, entry.size) {
                                    Some(read) => {
                                        facts.width = read.width;
                                        facts.height = read.height;
                                        facts.fps = read.frame_rate;
                                        facts.duration = read.duration;
                                    }
                                    None => {
                                        media_info.request(&entry.path, entry.modified, entry.size, || true, || {});
                                        pending += 1;
                                    }
                                }
                            }
                            if query::matches_all(&tokens, &facts) {
                                matches.push(entry.path.clone());
                            }
                        }
                        matches.sort();
                        let total = matches.len();
                        let limited: Vec<Location> = matches.into_iter().take(limit).collect();
                        let files = gio::spawn_blocking(move || {
                            limited
                                .iter()
                                .map(|path| {
                                    let mut info = file_info_blocking(path);
                                    info["name"] = json!(path.file_name().map(|name| name.to_string_lossy().into_owned()));
                                    info
                                })
                                .collect::<Vec<Value>>()
                        })
                        .await
                        .ok();
                        let Some(files) = files else {
                            call.respond(Err(worker_failed()));
                            return;
                        };
                        call.respond(Ok(json!({
                            "path": root.to_stored(),
                            "total": total,
                            "files": files,
                            "truncated": truncated,
                            "metadata_pending": pending,
                        })));
                    });
                }
            }
        }
        "files.state" | "files.state.get" => {
            let prepared = text_param(&call.params, "path").map(|path| (path.to_owned(), location(path)));
            match prepared {
                Err(err) => call.respond(Err(err)),
                Ok((path, file)) => spawn_reply(call, move || {
                    let state = file_state_at(&path, &file)?;
                    Ok(state_json(&path, &state))
                }),
            }
        }
        "metadata.get" => {
            let prepared = path_list_param(&call.params).map(|paths| paths.iter().map(|path| (*path).to_owned()).collect::<Vec<String>>());
            match prepared {
                Err(err) => call.respond(Err(err)),
                Ok(paths) => {
                    // Providers are loaded and the facts read on a worker; the media metadata, which only
                    // the GTK thread's `MediaInfo` holds, is looked up here between them.
                    let files: Vec<Location> = paths.iter().map(|path| location(path)).collect();
                    glib::spawn_future_local(async move {
                        if call.is_cancelled() {
                            return;
                        }
                        let snapshots = gio::spawn_blocking(move || {
                            paths
                                .into_iter()
                                .zip(files)
                                .map(|(path, file)| MetadataSnapshot {
                                    facts: file_facts_blocking(&file),
                                    mime: mime_type(&file),
                                    favourite: is_favourite(&file),
                                    path,
                                    file,
                                })
                                .collect::<Vec<MetadataSnapshot>>()
                        })
                        .await
                        .ok();
                        let Some(snapshots) = snapshots else {
                            call.respond(Err(worker_failed()));
                            return;
                        };
                        let media_info = MediaInfo::shared();
                        let metadata: Vec<Value> = snapshots
                            .iter()
                            .map(|snap| match snap.facts {
                                None => json!({"path": snap.path, "error": "no_such_file"}),
                                Some((is_dir, size, modified)) => {
                                    let picture_or_video = !is_dir
                                        && snap
                                            .mime
                                            .as_deref()
                                            .is_some_and(|mime| mime.starts_with("image/") || mime.starts_with("video/"));
                                    let (media, media_pending) = if picture_or_video {
                                        let mtime = modified.map_or(0, |seconds| seconds as i64);
                                        match media_info.get(&snap.file, mtime, size) {
                                            Some(read) => (Some(read), false),
                                            None => {
                                                media_info.request(&snap.file, mtime, size, || true, || {});
                                                (None, true)
                                            }
                                        }
                                    } else {
                                        (None, false)
                                    };
                                    metadata_json(&snap.path, &snap.file, is_dir, size, modified, snap.mime.clone(), snap.favourite, media, media_pending)
                                }
                            })
                            .collect();
                        call.respond(Ok(json!({"metadata": metadata})));
                    });
                }
            }
        }
        "thumbnails.get" => {
            let prepared = (|| {
                let size = match call.params.get("max_size").filter(|size| !size.is_null()) {
                    None => 256,
                    Some(size) => size
                        .as_i64()
                        .filter(|size| (1..=2048).contains(size))
                        .ok_or_else(|| Error::new("invalid_params", "the parameter max_size must be a whole number from 1 to 2048"))?,
                };
                let options = Options::from_params(&json!({
                    "format": call.params.get("format"),
                    "quality": call.params.get("quality"),
                }))?;
                let paths = path_list_param(&call.params)?.iter().map(|path| (*path).to_owned()).collect::<Vec<String>>();
                // The stamp and the crop setting are main-thread state (see `cached_still_png_with`): taken
                // here, per file, so the worker only reads and encodes.
                let crop_video = app_settings().boolean("thumbnails.crop-video");
                let snapshots = paths
                    .iter()
                    .map(|path| {
                        let file = location(path);
                        (path.clone(), thumbnail::stamp(&file), file)
                    })
                    .collect::<Vec<(String, i64, Location)>>();
                Ok((size as i32, options, crop_video, snapshots))
            })();
            match prepared {
                Err(err) => call.respond(Err(err)),
                Ok((size, options, crop_video, snapshots)) => spawn_reply(call, move || {
                    let thumbnails = snapshots
                        .into_iter()
                        .map(|(path, stamp, file)| match thumbnail::cached_still_png_with(&file, size, stamp, crop_video) {
                            Some((pixels, png)) => {
                                let picture = image_encode::transcode(&png, &options)?;
                                Ok(json!({
                                    "path": path,
                                    "size": pixels,
                                    "format": picture.format.name(),
                                    "mime_type": picture.format.mime_type(),
                                    "width": picture.width,
                                    "height": picture.height,
                                    "data": glib::base64_encode(&picture.bytes).as_str(),
                                }))
                            }
                            None => Ok(json!({"path": path, "data": null})),
                        })
                        .collect::<Result<Vec<Value>, Error>>()?;
                    Ok(json!({"thumbnails": thumbnails}))
                }),
            }
        }
        "upscaled.path" => {
            let prepared = match optional_text(&call.params, "path") {
                Ok(Some(path)) => Ok(location(path)),
                Ok(None) => window
                    .viewer_item()
                    .map(|item| item.path)
                    .ok_or_else(|| Error::new("no_media", "the viewer is not open")),
                Err(err) => Err(err),
            };
            match prepared {
                Err(err) => call.respond(Err(err)),
                Ok(original) => spawn_reply(call, move || {
                    let copy = crate::storage::upscaled::path_for(&original)
                        .map_err(|err| Error::new("unreadable", format!("cannot read {}: {err}", original.display())))?;
                    Ok(json!({"path": copy.to_string_lossy(), "exists": copy.is_file()}))
                }),
            }
        }
        "history.get" => {
            let prepared = text_param(&call.params, "path").map(|path| (path.to_owned(), location(path)));
            match prepared {
                Err(err) => call.respond(Err(err)),
                Ok((path, file)) => spawn_reply(call, move || {
                    let hash = history_hash_at(&path, &file)?;
                    Ok(history_value(&path, &hash))
                }),
            }
        }
        _ => {
            let answer = handle(&window, &call.method, &call.params);
            call.respond(answer);
        }
    }
}

/// Runs `work` on a worker thread and answers `call` with what it gives, from the main loop. A call the
/// transport has meanwhile given up on is dropped without running: running it now would land its (read-only)
/// work long after the caller was told it timed out.
fn spawn_reply<F>(call: IpcCall, work: F)
where
    F: FnOnce() -> Result<Value, Error> + Send + 'static,
{
    glib::spawn_future_local(async move {
        if call.is_cancelled() {
            return;
        }
        let answer = match gio::spawn_blocking(work).await {
            Ok(answer) => answer,
            Err(_) => Err(worker_failed()),
        };
        call.respond(answer);
    });
}

/// The error a call whose worker failed to finish is answered with.
fn worker_failed() -> Error {
    Error::new("file_error", "the request failed on a worker thread")
}

/// One item of a `files.search` walk, as the worker found it, before the query is matched against it.
struct Scanned {
    name: String,
    path: Location,
    is_dir: bool,
    size: u64,
    modified: i64,
    mime: String,
}

/// Walks `root` as `files.search` does — hidden items left out, subfolders where `recursive`, stopping after
/// `SEARCH_SCAN_LIMIT` items — on the calling (worker) thread, giving back every item found and whether the
/// walk was cut short.
fn walk_search(root: Location, recursive: bool) -> (Location, Vec<Scanned>, bool) {
    let mut scanned = Vec::new();
    let mut counted = 0usize;
    let mut truncated = false;
    let mut folders = vec![root.clone()];
    'walk: while let Some(folder) = folders.pop() {
        let Ok(files) = listing_blocking(&folder) else { continue };
        for file in files {
            let name = file.name.to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            counted += 1;
            if counted > SEARCH_SCAN_LIMIT {
                truncated = true;
                break 'walk;
            }
            let path = folder.join(&file.name);
            let is_dir = file.is_dir();
            if is_dir && recursive {
                folders.push(path.clone());
            }
            let mime = mime_type(&path).unwrap_or_default();
            scanned.push(Scanned { name, path, is_dir, size: file.size, modified: file.modified.unwrap_or_default(), mime });
        }
    }
    (root, scanned, truncated)
}

/// The MIME type of a file, guessed from its name.
fn mime_type(location: &Location) -> Option<String> {
    let name = location.name();
    let (content_type, _) = gio::content_type_guess(Some(std::path::Path::new(&name)), None::<&[u8]>);
    gio::content_type_get_mime_type(&content_type).map(|mime| mime.to_string())
}

/// The paths a request names in its "paths" list, each as text.
fn path_list_param(params: &Value) -> Result<Vec<&str>, Error> {
    params
        .get("paths")
        .and_then(Value::as_array)
        .ok_or_else(|| Error::new("invalid_params", "the parameter paths must be a list of paths"))?
        .iter()
        .map(|path| path.as_str().ok_or_else(|| Error::new("invalid_params", "each path must be text")))
        .collect()
}

/// What the file system and the app say about the file at `path`. A picture or video whose metadata is not read yet is
/// queued to be read, so its "media" is null and "media_pending" is true until a later request finds it.
fn file_metadata(path: &str) -> Value {
    let file = location(path);
    let Some((is_dir, size, modified)) = file_facts(&file) else {
        return json!({"path": path, "error": "no_such_file"});
    };
    let mime = mime_type(&file);
    let favourite = is_favourite(&file);
    let picture_or_video = mime.as_deref().is_some_and(|mime| mime.starts_with("image/") || mime.starts_with("video/"));
    let (media, media_pending) = if !is_dir && picture_or_video {
        // The playlist keys its metadata by the modification time in whole seconds, and the size.
        let mtime = modified.map_or(0, |seconds| seconds as i64);
        let media_info = MediaInfo::shared();
        match media_info.get(&file, mtime, size) {
            Some(read) => (Some(read), false),
            None => {
                media_info.request(&file, mtime, size, || true, || {});
                (None, true)
            }
        }
    } else {
        (None, false)
    };
    metadata_json(path, &file, is_dir, size, modified, mime, favourite, media, media_pending)
}

/// `file_metadata`'s answer from the facts a caller has already read, the media it already looked up (or
/// queued and is still waiting for), and whether the file is a favourite.
#[allow(clippy::too_many_arguments)]
fn metadata_json(
    path: &str,
    file: &Location,
    is_dir: bool,
    size: u64,
    modified: Option<f64>,
    mime: Option<String>,
    favourite: bool,
    media: Option<MediaMetadata>,
    media_pending: bool,
) -> Value {
    json!({
        "path": path,
        "name": file.file_name().map(|name| name.to_string_lossy().into_owned()),
        "is_dir": is_dir,
        "size": (!is_dir).then_some(size),
        "modified": modified,
        "mime_type": mime,
        "media": media.as_ref().map(media_json),
        "media_pending": media_pending,
        "favourite": favourite,
    })
}

fn media_json(media: &MediaMetadata) -> Value {
    json!({
        "width": media.width,
        "height": media.height,
        "duration": media.duration,
        "frame_rate": media.frame_rate,
        "codec": media.codec,
        "audio_codec": media.audio_codec,
        "bit_rate": media.bit_rate,
    })
}

/// The favourites, or an error if their database cannot be opened.
fn favourites_store() -> Result<&'static Favourites, Error> {
    Favourites::shared().ok_or_else(|| Error::new("file_error", "the favourites are unavailable"))
}

/// The state saved for the file at `path`. Reading it hashes the file, so it follows the file by content.
/// What the history holds of the file at `path`, as `history.get` answers.
pub fn history_json(path: &str) -> Result<Value, Error> {
    let hash = history_hash(path)?;
    Ok(history_value(path, &hash))
}

/// The content hash that keys the history of the file at `path`.
fn history_hash(path: &str) -> Result<String, Error> {
    history_hash_at(path, &location(path))
}

/// As `history_hash`, for a location already made ready on the GTK thread, so the hashing can run on a worker.
fn history_hash_at(path: &str, file: &Location) -> Result<String, Error> {
    crate::storage::file_settings::content_hash(file).map_err(|err| Error::new("file_error", format!("could not read {path}: {err}")))
}

/// The history of the file with content hash `hash`, which is at `path`.
pub fn history_value(path: &str, hash: &str) -> Value {
    let history = WatchHistory::shared();
    let entry = history.and_then(|history| history.entry(hash).ok().flatten());
    let heat = history.and_then(|history| history.heat(hash).ok()).unwrap_or_default();
    json!({
        "path": path,
        "hash": hash,
        "rating": history.and_then(|history| history.rating(hash).ok().flatten()),
        "views": entry.as_ref().map_or(0, |entry| entry.views),
        "watched_seconds": entry.as_ref().map_or(0.0, |entry| entry.watched_seconds),
        "plays": history.and_then(|history| history.plays(hash).ok()).unwrap_or_default(),
        "heat": heat.1,
        "heat_part_seconds": heat.0,
    })
}

/// Tells plugins a file became a favourite or stopped being one. The file is named by `path` alone, in the stored form
/// `favourites.get` takes, as `history.changed` names it.
pub fn favourite_changed(path: &Location, favourite: bool) {
    let file = crate::vfs::favourite_target(path);
    crate::plugins::queue_event("favourites.changed", json!({"path": file.to_stored(), "favourite": favourite}));
}

/// The history of every watched file, as `history.list` answers: like `history.get`, minus the heat, since a list of
/// all of them would be unwieldy with it.
fn history_list_json() -> Result<Value, Error> {
    let history = WatchHistory::shared().ok_or_else(|| Error::new("unavailable", "the viewing history is off"))?;
    let entries = history
        .all()
        .map_err(|err| Error::new("file_error", format!("could not read the viewing history: {err}")))?;
    let items: Vec<Value> = entries
        .iter()
        .map(|entry| {
            json!({
                "path": entry.path.to_stored(),
                "hash": entry.hash,
                "rating": history.rating(&entry.hash).ok().flatten(),
                "views": entry.views,
                "watched_seconds": entry.watched_seconds,
                "plays": history.plays(&entry.hash).unwrap_or_default(),
            })
        })
        .collect();
    Ok(json!({"history": items}))
}

/// What `history.set` was given, as far as it was given. `rating` is the outer `Some` when the parameter was
/// present at all; its `None` then means a null rating, which takes the rating away.
struct HistoryWrite {
    rating: Option<Option<u8>>,
    views: Option<u64>,
    watched_seconds: Option<f64>,
    plays: Option<Vec<i64>>,
}

/// Validates everything `history.set` was given — the rating's, views', watched seconds' and plays' ranges —
/// without touching the history, so a request is rejected whole instead of applying the parts that were
/// valid before the invalid one was reached.
fn parse_history_write(params: &Value) -> Result<HistoryWrite, Error> {
    let rating = match params.get("rating") {
        None => None,
        Some(rating) if rating.is_null() => Some(None),
        Some(rating) => {
            let value = rating.as_u64().filter(|value| (1..=100).contains(value));
            Some(Some(value.ok_or_else(|| Error::new("invalid_params", "the parameter rating must be from 1 to 100, or null"))? as u8))
        }
    };
    // Views are held in the database as an `i64`, so a count past that is out of range here rather than
    // wrapping negative there.
    let views = match params.get("views") {
        None => None,
        Some(views) => Some(
            views
                .as_u64()
                .filter(|views| *views <= i64::MAX as u64)
                .ok_or_else(|| Error::new("invalid_params", "the parameter views must be a whole number"))?,
        ),
    };
    let watched_seconds = match params.get("watched_seconds") {
        None => None,
        Some(seconds) => Some(
            seconds
                .as_f64()
                .filter(|seconds| seconds.is_finite() && *seconds >= 0.0)
                .ok_or_else(|| Error::new("invalid_params", "the parameter watched_seconds must be a number of seconds"))?,
        ),
    };
    let plays = match params.get("plays") {
        None => None,
        Some(plays) => Some(
            plays
                .as_array()
                .and_then(|plays| plays.iter().map(|play| play.as_i64().filter(|play| *play >= 0)).collect::<Option<Vec<_>>>())
                .ok_or_else(|| Error::new("invalid_params", "the parameter plays must be a list of times in seconds"))?,
        ),
    };
    Ok(HistoryWrite { rating, views, watched_seconds, plays })
}

/// Applies what `history.set` is given. Everything is validated first (see `parse_history_write`); the parts
/// of the history that were not given keep the values they already have.
fn set_history(path: &str, params: &Value) -> Result<(), Error> {
    let write = parse_history_write(params)?;
    let hash = history_hash(path)?;
    let history = WatchHistory::shared().ok_or_else(|| Error::new("unavailable", "the viewing history is off"))?;
    let failed = |err: rusqlite::Error| Error::new("file_error", format!("could not save the history of {path}: {err}"));
    if let Some(rating) = write.rating {
        history.set_rating(&hash, rating).map_err(failed)?;
    }
    if write.views.is_some() || write.watched_seconds.is_some() || write.plays.is_some() {
        let held = history.entry(&hash).ok().flatten();
        let plays = match write.plays {
            Some(plays) => plays,
            None => history.plays(&hash).map_err(failed)?,
        };
        let views = write.views.unwrap_or_else(|| held.as_ref().map_or(0, |entry| entry.views));
        let seconds = write.watched_seconds.unwrap_or_else(|| held.as_ref().map_or(0.0, |entry| entry.watched_seconds));
        history.replace(&hash, &location(path), views, seconds, &plays).map_err(failed)?;
    }
    crate::plugins::queue_event("history.changed", history_value(path, &hash));
    Ok(())
}

fn file_state(path: &str) -> Result<FileSettings, Error> {
    file_state_at(path, &location(path))
}

/// As `file_state`, for a location already made ready on the GTK thread, so the hashing and reading can run
/// on a worker.
fn file_state_at(path: &str, file: &Location) -> Result<FileSettings, Error> {
    FileSettings::for_file(file).map_err(|err| Error::new("file_error", format!("could not read the state of {path}: {err}")))
}

/// What the IPC says about a file's state.
fn state_json(path: &str, state: &FileSettings) -> Value {
    json!({"path": path, "hash": state.hash(), "values": yaml_mapping_json(state.values())})
}

fn yaml_mapping_json(mapping: &Mapping) -> Value {
    let mut values = Map::new();
    for (key, value) in mapping {
        let key = key.as_str().map_or_else(|| format!("{key:?}"), str::to_owned);
        values.insert(key, yaml_to_json(value));
    }
    Value::Object(values)
}

fn yaml_to_json(value: &YamlValue) -> Value {
    match value {
        YamlValue::Null => Value::Null,
        YamlValue::Bool(flag) => Value::Bool(*flag),
        YamlValue::Number(number) => number
            .as_i64()
            .map(Value::from)
            .or_else(|| number.as_u64().map(Value::from))
            .or_else(|| number.as_f64().and_then(serde_json::Number::from_f64).map(Value::Number))
            .unwrap_or(Value::Null),
        YamlValue::String(text) => Value::String(text.clone()),
        YamlValue::Sequence(items) => Value::Array(items.iter().map(yaml_to_json).collect()),
        YamlValue::Mapping(mapping) => yaml_mapping_json(mapping),
        YamlValue::Tagged(tagged) => yaml_to_json(&tagged.value),
    }
}

fn json_to_yaml(value: &Value) -> YamlValue {
    match value {
        Value::Null => YamlValue::Null,
        Value::Bool(flag) => YamlValue::Bool(*flag),
        Value::Number(number) => {
            if let Some(integer) = number.as_i64() {
                YamlValue::Number(integer.into())
            } else if let Some(unsigned) = number.as_u64() {
                YamlValue::Number(unsigned.into())
            } else {
                YamlValue::Number(number.as_f64().unwrap_or(0.0).into())
            }
        }
        Value::String(text) => YamlValue::String(text.clone()),
        Value::Array(items) => YamlValue::Sequence(items.iter().map(json_to_yaml).collect()),
        Value::Object(values) => YamlValue::Mapping(
            values.iter().map(|(key, value)| (YamlValue::String(key.clone()), json_to_yaml(value))).collect(),
        ),
    }
}

fn all_settings_json() -> Value {
    let settings = app_settings();
    let mut values = Map::new();
    for key in settings.keys() {
        values.insert(key.clone(), variant_json(&settings.value(&key)));
    }
    Value::Object(values)
}

/// The JSON form of a setting's value. A type without a JSON equivalent is its GVariant text.
fn variant_json(value: &glib::Variant) -> Value {
    match value.type_().as_str() {
        "b" => value.get::<bool>().map_or(Value::Null, Value::Bool),
        "y" => value.get::<u8>().map_or(Value::Null, Value::from),
        "n" => value.get::<i16>().map_or(Value::Null, Value::from),
        "q" => value.get::<u16>().map_or(Value::Null, Value::from),
        "i" => value.get::<i32>().map_or(Value::Null, Value::from),
        "u" => value.get::<u32>().map_or(Value::Null, Value::from),
        "x" => value.get::<i64>().map_or(Value::Null, Value::from),
        "t" => value.get::<u64>().map_or(Value::Null, Value::from),
        "d" => value.get::<f64>().and_then(serde_json::Number::from_f64).map_or(Value::Null, Value::Number),
        "s" => value.str().map_or(Value::Null, |text| Value::String(text.to_owned())),
        _ if value.type_().is_array() || value.type_().is_tuple() => {
            Value::Array(value.iter().map(|item| variant_json(&item)).collect())
        }
        _ => Value::String(value.print(false).to_string()),
    }
}

/// The GVariant of `value` as type `ty`, if it fits.
fn json_to_variant(value: &Value, ty: &glib::VariantTy) -> Option<glib::Variant> {
    match ty.as_str() {
        "b" => value.as_bool().map(|flag| flag.to_variant()),
        "y" => value.as_u64().and_then(|number| u8::try_from(number).ok()).map(|number| number.to_variant()),
        "n" => value.as_i64().and_then(|number| i16::try_from(number).ok()).map(|number| number.to_variant()),
        "q" => value.as_u64().and_then(|number| u16::try_from(number).ok()).map(|number| number.to_variant()),
        "i" => value.as_i64().and_then(|number| i32::try_from(number).ok()).map(|number| number.to_variant()),
        "u" => value.as_u64().and_then(|number| u32::try_from(number).ok()).map(|number| number.to_variant()),
        "x" => value.as_i64().map(|number| number.to_variant()),
        "t" => value.as_u64().map(|number| number.to_variant()),
        "d" => value.as_f64().map(|number| number.to_variant()),
        "s" => value.as_str().map(|text| text.to_variant()),
        _ if ty.is_array() => {
            let items: Option<Vec<_>> = value.as_array()?.iter().map(|item| json_to_variant(item, ty.element())).collect();
            Some(glib::Variant::array_from_iter_with_type(ty.element(), items?))
        }
        _ if ty.is_tuple() => {
            let items = value.as_array()?;
            if items.len() != ty.n_items() {
                return None;
            }
            let items: Option<Vec<_>> = items.iter().zip(members(ty)).map(|(item, member)| json_to_variant(item, member)).collect();
            Some(glib::Variant::tuple_from_iter(items?))
        }
        _ => glib::Variant::parse(Some(ty), value.as_str()?).ok(),
    }
}

fn members(ty: &glib::VariantTy) -> impl Iterator<Item = &glib::VariantTy> {
    std::iter::successors(ty.first(), |member| member.next())
}

/// Refuses an IPC write to a `remote.` setting. Those keys name the transports themselves (the socket
/// path above all), so letting a request retarget them would aim the server at an arbitrary path; they
/// stay changeable in Preferences only.
fn check_ipc_writable(key: &str) -> Result<(), Error> {
    if key.starts_with("remote.") {
        Err(Error::new(
            "forbidden_setting",
            format!("the setting {key} cannot be changed over IPC; change it in Preferences"),
        ))
    } else {
        Ok(())
    }
}

/// The variant to set the setting `key` to, or None to reset it. A null value resets it.
fn prepare_setting(settings: &Settings, key: &str, value: &Value) -> Result<Option<glib::Variant>, Error> {
    check_ipc_writable(key)?;
    if !settings.has(key) {
        return Err(no_setting(key));
    }
    if value.is_null() {
        return Ok(None);
    }
    let Some(ty) = settings.value_type(key) else { return Err(no_setting(key)) };
    let variant = json_to_variant(value, &ty)
        .ok_or_else(|| Error::new("invalid_params", format!("the setting {key} takes a value of type {}", ty.as_str())))?;
    if !settings.range_check(key, &variant) {
        return Err(Error::new("invalid_params", format!("the value for the setting {key} is out of range")));
    }
    Ok(Some(variant))
}

fn set_variant(settings: &Settings, key: &str, value: &glib::Variant) -> Result<(), Error> {
    settings.set_value(key, value).map_err(|err| Error::new("invalid_params", err.to_string()))
}

/// Sets the setting `key` to `value`, or resets it for a null, and gives the value saved.
fn set_setting(settings: &Settings, key: &str, value: &Value) -> Result<Value, Error> {
    match prepare_setting(settings, key, value)? {
        Some(value) => set_variant(settings, key, &value)?,
        None => {
            if !settings.reset_key(key) {
                return Err(no_setting(key));
            }
        }
    }
    Ok(variant_json(&settings.value(key)))
}

fn no_setting(key: &str) -> Error {
    Error::new("no_such_setting", format!("no setting named {key}"))
}

/// A viewer screenshot encoded as `options` ask, with the size of the picture it was made from.
fn screenshot_result(texture: &gtk::gdk::Texture, options: &Options) -> Result<Value, Error> {
    let png = texture.save_to_png_bytes();
    let picture = image_encode::transcode(&png, options)?;
    Ok(json!({
        "format": picture.format.name(),
        "mime_type": picture.format.mime_type(),
        "width": picture.width,
        "height": picture.height,
        "source_width": texture.width(),
        "source_height": texture.height(),
        "data": glib::base64_encode(&picture.bytes).as_str(),
    }))
}

/// A whole number in `value`, or `None` for anything else. A number written with a fraction that is
/// whole (3.0) counts.
fn int_value(value: &Value) -> Option<i32> {
    if value.is_boolean() {
        return None;
    }
    if let Some(number) = value.as_i64() {
        return i32::try_from(number).ok();
    }
    let number = value.as_f64()?;
    (number.fract() == 0.0 && number >= f64::from(i32::MIN) && number <= f64::from(i32::MAX)).then_some(number as i32)
}

/// The crop bounds in `params`, as the pixels cropped from each side of a picture: `bounds` as
/// [top, right, bottom, left] or as {"top", "right", "bottom", "left"}, or those four fields at the top level.
fn bounds_param(params: &Value) -> Result<PixelBounds, Error> {
    let shape = || Error::new("invalid_params", "the bounds must be given as top, right, bottom and left in pixels, or as a bounds list [top, right, bottom, left]");
    let from_object = |source: &Value| -> Result<PixelBounds, Error> {
        let edge = |key: &str| {
            source
                .get(key)
                .and_then(int_value)
                .ok_or_else(|| Error::new("invalid_params", format!("the bounds need a whole number for {key}")))
        };
        Ok(PixelBounds { top: edge("top")?, right: edge("right")?, bottom: edge("bottom")?, left: edge("left")? })
    };
    match params.get("bounds").filter(|bounds| !bounds.is_null()) {
        Some(Value::Array(items)) => {
            if items.len() != 4 {
                return Err(shape());
            }
            let edge = |index: usize| items[index].clone();
            let whole = |index: usize| int_value(&edge(index)).ok_or_else(shape);
            Ok(PixelBounds { top: whole(0)?, right: whole(1)?, bottom: whole(2)?, left: whole(3)? })
        }
        Some(source) => from_object(source),
        None => from_object(params),
    }
}

/// The timestamps in `params`, in seconds from the start of the video: at most twelve, each 0 or more.
fn timestamps_param(params: &Value) -> Result<Vec<f64>, Error> {
    let invalid = |message: &str| Error::new("invalid_params", message.to_owned());
    let Some(values) = params.get("timestamps").and_then(Value::as_array) else {
        return Err(invalid("the parameter timestamps must be a list of positions in seconds from the start of the video"));
    };
    if values.is_empty() {
        return Err(invalid("timestamps must name at least one position"));
    }
    if values.len() > 12 {
        return Err(invalid("at most 12 timestamps per call"));
    }
    values
        .iter()
        .map(|value| {
            value
                .as_f64()
                .filter(|seconds| !value.is_boolean() && seconds.is_finite() && *seconds >= 0.0)
                .ok_or_else(|| invalid("each timestamp must be a number of seconds, 0 or more"))
        })
        .collect()
}

fn text_param<'a>(params: &'a Value, key: &str) -> Result<&'a str, Error> {
    params
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| Error::new("invalid_params", format!("the parameter {key} must be text")))
}

fn optional_text<'a>(params: &'a Value, key: &str) -> Result<Option<&'a str>, Error> {
    match params.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(_) => text_param(params, key).map(Some),
    }
}

fn optional_bool(params: &Value, key: &str) -> Result<Option<bool>, Error> {
    match params.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(_) => bool_param(params, key).map(Some),
    }
}

fn message_id(params: &Value) -> Result<u64, Error> {
    params
        .get("id")
        .and_then(Value::as_u64)
        .ok_or_else(|| Error::new("invalid_params", "the parameter id must be a message's id"))
}

fn no_message(id: u64) -> Error {
    Error::new("no_such_message", format!("no message with id {id} is up"))
}

fn bool_param(params: &Value, key: &str) -> Result<bool, Error> {
    params
        .get(key)
        .and_then(Value::as_bool)
        .ok_or_else(|| Error::new("invalid_params", format!("the parameter {key} must be true or false")))
}

/// The id of the tab at the position given by the request's "index".
fn index_param(window: &Window, params: &Value) -> Result<u64, Error> {
    let index = params
        .get("index")
        .and_then(Value::as_u64)
        .ok_or_else(|| Error::new("invalid_params", "the parameter index must be a tab position"))?;
    window
        .tab_id_at(index as usize)
        .ok_or_else(|| Error::new("no_such_tab", format!("no tab at index {index}")))
}

/// The id of the tab named by the request's "id", which must be an open tab.
fn id_param(window: &Window, params: &Value) -> Result<u64, Error> {
    let id = params
        .get("id")
        .and_then(Value::as_u64)
        .ok_or_else(|| Error::new("invalid_params", "the parameter id must be a tab id"))?;
    if window.has_tab(id) {
        Ok(id)
    } else {
        Err(no_tab(id))
    }
}

/// The tab a request names: its id, or the selected tab for "current".
fn tab_param(window: &Window, params: &Value) -> Result<u64, Error> {
    match params.get("tab") {
        Some(Value::String(text)) if text.as_str() == "current" => {
            let index = window.current_index().ok_or_else(|| Error::new("no_such_tab", "no tab is open"))?;
            window.tab_id_at(index).ok_or_else(|| Error::new("no_such_tab", "no tab is open"))
        }
        Some(value) => {
            let id = value
                .as_u64()
                .ok_or_else(|| Error::new("invalid_params", "tab must be an id or \"current\""))?;
            if window.has_tab(id) {
                Ok(id)
            } else {
                Err(no_tab(id))
            }
        }
        None => Err(Error::new("invalid_params", "the parameter tab is required")),
    }
}

/// A count parameter, such as the steps of a navigation. Defaults to 1 when absent.
fn count_param(params: &Value, key: &str) -> Result<u32, Error> {
    match params.get(key) {
        None | Some(Value::Null) => Ok(1),
        Some(value) => value
            .as_u64()
            .and_then(|count| u32::try_from(count).ok())
            .ok_or_else(|| Error::new("invalid_params", format!("the parameter {key} must be a whole number"))),
    }
}

/// The location a request's parameter names: a path, or a URI.
fn location_param(params: &Value, key: &str) -> Result<Location, Error> {
    Ok(location(text_param(params, key)?))
}

/// The location `text` names, with the provider of its scheme made ready, since what follows may use it straight away.
fn location(text: &str) -> Location {
    let location = Location::from_stored(text);
    // A scheme nothing provides is reported by whatever reads the location.
    let _ = vfs::provider_for(&location);
    location
}

/// Everything listed in `folder`, as each file's metadata.
fn listing(folder: &Location) -> Result<Vec<Metadata>, vfs::VfsError> {
    let provider = vfs::provider_for(folder)?;
    let mut files = Vec::new();
    provider.list(folder, &vfs::Cancel::new(), &mut |batch| files.extend(batch))?;
    Ok(files)
}

/// The name and location of each item in a folder, sorted by name, hidden items included.
fn folder_entries(folder: &Location) -> Result<Vec<(String, Location)>, Error> {
    let files = listing(folder)
        .map_err(|err| Error::new("not_a_folder", format!("cannot list {}: {err}", folder.display())))?;
    let mut entries: Vec<(String, Location)> =
        files.into_iter().map(|file| (file.name.to_string_lossy().into_owned(), folder.join(file.name))).collect();
    entries.sort();
    Ok(entries)
}

/// `listing`, for a worker thread: the provider is taken as registered (the GTK thread made it ready), since
/// loading one needs the main thread's loader, which a worker does not have.
fn listing_blocking(folder: &Location) -> Result<Vec<Metadata>, vfs::VfsError> {
    let provider = vfs::blocking::provider_for(folder)?;
    let mut files = Vec::new();
    provider.list(folder, &vfs::Cancel::new(), &mut |batch| files.extend(batch))?;
    Ok(files)
}

/// `folder_entries`, for a worker thread, with the same error `files.list` gives for a folder it cannot list.
fn folder_entries_blocking(folder: &Location) -> Result<Vec<(String, Location)>, Error> {
    let files =
        listing_blocking(folder).map_err(|err| Error::new("not_a_folder", format!("cannot list {}: {err}", folder.display())))?;
    let mut entries: Vec<(String, Location)> =
        files.into_iter().map(|file| (file.name.to_string_lossy().into_owned(), folder.join(file.name))).collect();
    entries.sort();
    Ok(entries)
}

/// `file_facts`, for a worker thread: local files are statted as there; others go through the registered
/// provider directly (see `listing_blocking`).
fn file_facts_blocking(location: &Location) -> Option<(bool, u64, Option<f64>)> {
    if let Some(path) = location.as_local_path() {
        let metadata = std::fs::metadata(path).ok()?;
        let modified = metadata.modified().ok().and_then(|time| time.duration_since(UNIX_EPOCH).ok());
        return Some((metadata.is_dir(), metadata.len(), modified.map(|since| since.as_secs_f64())));
    }
    let file = vfs::blocking::stat(location).ok()?;
    Some((file.is_dir(), file.size, file.modified.map(|seconds| seconds as f64)))
}

/// `file_info`, for a worker thread.
fn file_info_blocking(location: &Location) -> Value {
    let facts = file_facts_blocking(location);
    let is_dir = facts.is_some_and(|(is_dir, _, _)| is_dir);
    let size = facts.filter(|(is_dir, _, _)| !is_dir).map(|(_, size, _)| size);
    let modified = facts.and_then(|(_, _, modified)| modified);
    json!({"path": location.to_stored(), "is_dir": is_dir, "size": size, "modified": modified})
}

/// Whether a file is a folder, its size, and when it was last modified, in seconds since the Unix epoch.
fn file_facts(location: &Location) -> Option<(bool, u64, Option<f64>)> {
    if let Some(path) = location.as_local_path() {
        let metadata = std::fs::metadata(path).ok()?;
        let modified = metadata.modified().ok().and_then(|time| time.duration_since(UNIX_EPOCH).ok());
        return Some((metadata.is_dir(), metadata.len(), modified.map(|since| since.as_secs_f64())));
    }
    let file = vfs::provider_for(location).ok()?.stat(location).ok()?;
    Some((file.is_dir(), file.size, file.modified.map(|seconds| seconds as f64)))
}

/// What the IPC says about one item: its path, whether it is a folder, its size in bytes for a file, and when it
/// was last modified, in seconds since the Unix epoch.
fn file_info(location: &Location) -> Value {
    let facts = file_facts(location);
    let is_dir = facts.is_some_and(|(is_dir, _, _)| is_dir);
    let size = facts.filter(|(is_dir, _, _)| !is_dir).map(|(_, size, _)| size);
    let modified = facts.and_then(|(_, _, modified)| modified);
    json!({"path": location.to_stored(), "is_dir": is_dir, "size": size, "modified": modified})
}

/// The most items a search looks at, so one request cannot walk a whole tree without bound.
const SEARCH_SCAN_LIMIT: usize = 20_000;
const SEARCH_DEFAULT_LIMIT: usize = 100;
const SEARCH_MAX_LIMIT: usize = 1000;

fn unit_name(unit: Unit) -> &'static str {
    match unit {
        Unit::Seconds => "seconds",
        Unit::Percent => "percent",
        Unit::Times => "times",
        Unit::Degrees => "degrees",
        Unit::Frames => "frames",
    }
}

/// `files.search`: the items under a folder that match a search bar query.
fn search_files(window: &Window, params: &Value) -> Result<Value, Error> {
    let text = text_param(params, "query")?;
    let tokens = query::parse(text);
    if tokens.is_empty() {
        return Err(Error::new("invalid_params", "the parameter query must not be empty"));
    }
    let recursive = optional_bool(params, "recursive")?.unwrap_or(false);
    let limit = match params.get("limit").filter(|limit| !limit.is_null()) {
        None => SEARCH_DEFAULT_LIMIT,
        Some(limit) => limit
            .as_u64()
            .filter(|limit| (1..=SEARCH_MAX_LIMIT as u64).contains(limit))
            .ok_or_else(|| Error::new("invalid_params", format!("the parameter limit must be a whole number from 1 to {SEARCH_MAX_LIMIT}")))?
            as usize,
    };
    let root = match optional_text(params, "path")? {
        Some(path) => location(path),
        None => window.current_path().ok_or_else(|| Error::new("no_folder", "no folder is shown"))?,
    };
    if !file_facts(&root).is_some_and(|(is_dir, _, _)| is_dir) {
        return Err(Error::new("not_a_folder", format!("{} is not a folder", root.display())));
    }

    let needs_metadata = tokens.iter().any(query::Token::needs_metadata);
    let media_info = MediaInfo::shared();
    let mut pending = 0usize;
    let mut scanned = 0usize;
    let mut truncated = false;
    let mut matches: Vec<Location> = Vec::new();
    let mut folders = vec![root.clone()];
    'walk: while let Some(folder) = folders.pop() {
        let Ok(files) = listing(&folder) else { continue };
        for file in files {
            let name = file.name.to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            scanned += 1;
            if scanned > SEARCH_SCAN_LIMIT {
                truncated = true;
                break 'walk;
            }
            let path = folder.join(&file.name);
            let is_dir = file.is_dir();
            if is_dir && recursive {
                folders.push(path.clone());
            }
            let modified = file.modified.unwrap_or_default();
            let mime = mime_type(&path).unwrap_or_default();
            let mut facts = Facts {
                name,
                content_type: mime.clone(),
                size: if is_dir { 0 } else { file.size },
                modified,
                ..Facts::default()
            };
            let picture_or_video = mime.starts_with("image/") || mime.starts_with("video/");
            if needs_metadata && !is_dir && picture_or_video {
                match media_info.get(&path, modified, file.size) {
                    Some(read) => {
                        facts.width = read.width;
                        facts.height = read.height;
                        facts.fps = read.frame_rate;
                        facts.duration = read.duration;
                    }
                    None => {
                        media_info.request(&path, modified, file.size, || true, || {});
                        pending += 1;
                    }
                }
            }
            if query::matches_all(&tokens, &facts) {
                matches.push(path);
            }
        }
    }
    matches.sort();
    let total = matches.len();
    let files: Vec<Value> = matches
        .iter()
        .take(limit)
        .map(|path| {
            let mut info = file_info(path);
            info["name"] = json!(path.file_name().map(|name| name.to_string_lossy().into_owned()));
            info
        })
        .collect();
    Ok(json!({
        "path": root.to_stored(),
        "total": total,
        "files": files,
        "truncated": truncated,
        "metadata_pending": pending,
    }))
}

fn no_tab(id: u64) -> Error {
    Error::new("no_such_tab", format!("no tab {id}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_settings_cannot_be_written_over_ipc() {
        for key in ["remote.socket.path", "remote.tcp.enabled", "remote.http.port", "remote.external-access"] {
            let error = check_ipc_writable(key).unwrap_err();
            assert_eq!(error.code, "forbidden_setting", "{key}");
        }
        assert!(check_ipc_writable("browse.item-size").is_ok());
        assert!(check_ipc_writable("remote").is_ok());
    }

    #[test]
    fn a_history_write_is_validated_whole_before_any_of_it_is_applied() {
        // Each of these pairs a valid rating with an out-of-range companion: parsing must refuse the lot, so
        // `set_history` never writes the rating and then discovers the rest was invalid.
        for params in [
            json!({"rating": 50, "views": -1}),
            json!({"rating": 50, "views": u64::MAX}),
            json!({"rating": 50, "watched_seconds": -1.0}),
            json!({"rating": 50, "plays": [100, -1]}),
            json!({"rating": 0, "views": 1}),
            json!({"rating": 101, "views": 1}),
        ] {
            let error = parse_history_write(&params).unwrap_err();
            assert_eq!(error.code, "invalid_params", "{params}");
        }
        let write = parse_history_write(&json!({"rating": null, "views": 3, "watched_seconds": 12.5, "plays": [100, 200]})).unwrap();
        assert_eq!(write.rating, Some(None), "a null rating takes the rating away");
        assert_eq!(write.views, Some(3));
        assert_eq!(write.watched_seconds, Some(12.5));
        assert_eq!(write.plays, Some(vec![100, 200]));
        let write = parse_history_write(&json!({"rating": 80})).unwrap();
        assert_eq!(write.rating, Some(Some(80)));
        assert_eq!((write.views, write.watched_seconds, write.plays.as_deref()), (None, None, None), "what was not given stays given-out");
    }

    #[test]
    fn a_search_walk_skips_hidden_items_and_stays_in_its_folder_unless_recursive() {
        let dir = std::env::temp_dir().join(format!("rsimgv-remote-walk-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("a.txt"), b"a").unwrap();
        std::fs::write(dir.join(".hidden"), b"h").unwrap();
        std::fs::write(dir.join("sub").join("b.txt"), b"b").unwrap();
        let root = Location::local(&dir);

        let (_, scanned, truncated) = walk_search(root.clone(), false);
        let names: Vec<&str> = scanned.iter().map(|entry| entry.name.as_str()).collect();
        assert!(!truncated);
        assert!(names.contains(&"a.txt") && names.contains(&"sub"), "{names:?}");
        assert!(!names.contains(&".hidden") && !names.contains(&"b.txt"), "{names:?}");

        let (_, scanned, _) = walk_search(root, true);
        assert!(scanned.iter().any(|entry| entry.name == "b.txt"), "recursive finds the subfolder's file");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn metadata_answers_from_read_facts_keep_their_shape() {
        let file = Location::local("/somewhere/photo.jpg");
        let media = MediaMetadata { width: Some(640), height: Some(480), ..MediaMetadata::default() };
        let info = metadata_json("/somewhere/photo.jpg", &file, false, 123, Some(456.5), Some("image/jpeg".to_owned()), true, Some(media), false);
        assert_eq!(info["path"], "/somewhere/photo.jpg");
        assert_eq!(info["name"], "photo.jpg");
        assert_eq!(info["size"], 123);
        assert_eq!(info["modified"], 456.5);
        assert_eq!(info["media"]["width"], 640);
        assert_eq!(info["media_pending"], false);
        assert_eq!(info["favourite"], true);

        let pending = metadata_json("/somewhere/photo.jpg", &file, false, 123, None, None, false, None, true);
        assert_eq!(pending["media"], Value::Null);
        assert_eq!(pending["media_pending"], true);
        assert_eq!(pending["mime_type"], Value::Null);
    }

    #[test]
    fn a_local_files_facts_are_read_for_a_worker() {
        let dir = std::env::temp_dir().join(format!("rsimgv-remote-facts-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("note.txt");
        std::fs::write(&file, b"12345").unwrap();
        let location = Location::local(&file);

        let info = file_info_blocking(&location);
        assert_eq!(info["is_dir"], false);
        assert_eq!(info["size"], 5);
        assert!(info["modified"].is_number());
        assert_eq!(file_facts_blocking(&Location::local("/nonexistent/rsimgv-note.txt")), None);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
