//! The MCP (Model Context Protocol) server: MCP clients such as Claude control rsimgv over a local
//! HTTP endpoint (streamable HTTP transport, JSON responses), as documented in docs/MCP.md.
//!
//! This is built into rsimgv (it replaced the bundled Python plugin of the same name): HTTP requests
//! are handled on worker threads, and every host call is queued to the GTK main thread over the same
//! channel the IPC transports use (`ipc::Call`), so tools run against the window exactly as the JSON
//! IPC methods do. The tool catalogue, with what is left out and why, is in docs/MCP.md.

use std::io::{BufReader, Read, Write};
use std::net::{IpAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, OnceLock};
use std::thread::JoinHandle;
use std::time::Duration;

use gtk::gio;
use serde_json::{json, Map, Value};

use crate::services::ipc::{bearer_token, read_line_capped, request, token_matches, Call, LineRead, MAX_LINE};

/// The MCP protocol versions offered, newest first.
const PROTOCOL_VERSIONS: [&str; 3] = ["2025-06-18", "2025-03-26", "2024-11-05"];
/// How long a tool waits for the GTK thread to answer a host call: a little over the host's 120 s
/// wait for plugin actions.
const CALL_TIMEOUT: Duration = Duration::from_secs(130);
/// The largest HTTP body accepted, in bytes.
const MAX_BODY: usize = 1_000_000;
const MAX_THUMBNAILS: usize = 12;
const MAX_METADATA_PATHS: usize = 50;
const MAX_PLAYLIST_PATHS: usize = 200;
const MAX_STEPS: i64 = 20;
/// How long a connection may idle between reads or block on a write before it is closed.
const IO_TIMEOUT: Duration = Duration::from_secs(30);
/// The most HTTP headers accepted, and the most bytes of headers in one request.
const MAX_HEADERS: usize = 100;
const MAX_HEADER_BYTES: usize = 64 * 1024;
/// How often an idle listener checks whether it has been told to stop.
const ACCEPT_POLL: Duration = Duration::from_millis(50);
/// Host names that count as this machine for the Host and Origin checks made when no token is set.
const LOCAL_HOSTS: [&str; 3] = ["127.0.0.1", "localhost", "::1"];

/// Which MCP server to serve. `enabled` is off by default, like the other remote transports. A
/// `bind_address` that is not loopback is refused unless `token` is set, so the server cannot be
/// exposed to a network unauthenticated by accident.
#[derive(Clone, Debug)]
pub struct Config {
    pub enabled: bool,
    pub port: u16,
    pub bind_address: String,
    pub token: String,
    pub read_only: bool,
    pub allow_raw_methods: bool,
}

/// A tool failure the model should see as a tool result, not a protocol error.
type ToolResult<T> = Result<T, String>;

fn tool_error(message: impl Into<String>) -> String {
    message.into()
}

/// A tool's result: one JSON value (sent as text and as structured content), or ready-made MCP
/// content blocks (text and images).
enum ToolOutput {
    Json(Value),
    Blocks(Vec<Value>),
}

// Actions and settings that stay out of reach of MCP clients; see docs/MCP.md for the reasons.
const EXCLUDED_ACTIONS: &[&str] = &[
    "app.quit", "win.notify",
    // Dialogs and modal editors that wait for a person at the desktop.
    "win.settings", "win.settings-option", "nav.open-folder", "nav.edit-location", "nav.bookmark",
    "playlist.load", "playlist.save", "playlist.clear", "browse.properties", "win.toggle-keybinds",
    "item.edit-tags", "item.edit-performers", "item.edit-properties",
    // Clearing a cache asks first, then deletes; it is not a thing to do on a model's say-so.
    "cache.clear-thumbnails", "cache.clear-frames", "cache.clear-durations", "cache.clear-copies", "cache.clear-all",
    // Needs the script its binding names; a remote call has no binding to take it from, and the host does not run it.
    "script",
    // Need a pointer or a drag.
    "browse.show-tooltip", "video.edit-crop",
    // Keyboard cursor, marking and search, which depend on focus; select_file is the reliable route.
    "cursor.toggle-mark", "cursor.select-all", "search.toggle", "search.focus",
    "playlist.move", "playlist.remove-selected", "win.focus",
    // Layout chrome.
    "win.toggle-sidebar", "win.toggle-filesystem", "win.toggle-bookmarks", "win.toggle-playlist",
    "win.playlist-detach", "view.pin", "view.toggle-thumbnail-bar", "view.toggle-thumbnail-bar-pin",
    "view.toggle-thumbnail-bar-overlay", "view.toggle-status-bar",
    // The names the excluded actions had before the actions were regrouped, which rsimgv still runs.
    "win.settings-keybindings", "win.open-folder", "win.edit-location", "win.bookmark-folder",
    "win.playlist-load", "win.playlist-save", "win.playlist-clear",
    "image.zoom-in-at-pointer", "image.zoom-out-at-pointer",
    "browse.first", "browse.last", "browse.select-all", "browse.toggle-mark", "browse.toggle-search", "browse.open",
];
const EXCLUDED_ACTION_PREFIXES: &[&str] = &[
    "cursor.", "tree.",
    "browse.cursor-", "browse.keep-", "browse.extend-", "playlist.cursor-", "playlist.extend-", "playlist.move-",
    "playlist.select-", "playlist.toggle-search", "playlist.focus-search", "win.focus-",
];
/// Choices of an action that stay out of reach while the action itself does not: zooming at the pointer needs one.
const EXCLUDED_TARGETS: &[(&str, &str)] = &[("zoom.in", "pointer"), ("zoom.out", "pointer")];
/// Settings groups an MCP client may not read or change: which plugins load, and the remote control
/// settings themselves (the host already refuses writes to `remote.`; the MCP token must not be
/// readable either, least of all by a model).
const EXCLUDED_SETTING_PREFIXES: &[&str] = &["plugins.", "remote."];

fn action_excluded(name: &str, target: Option<&str>) -> bool {
    EXCLUDED_ACTIONS.contains(&name)
        || EXCLUDED_ACTION_PREFIXES.iter().any(|prefix| name.starts_with(prefix))
        || target.is_some_and(|target| EXCLUDED_TARGETS.contains(&(name, target)))
}

fn setting_excluded(key: &str) -> bool {
    EXCLUDED_SETTING_PREFIXES.iter().any(|prefix| key.starts_with(prefix))
}

// Tool registry ---------------------------------------------------------------

/// One tool as listed to MCP clients, with the flags its listing and the read-only filter need.
struct ToolDef {
    name: &'static str,
    title: &'static str,
    description: &'static str,
    schema: Value,
    read_only: bool,
    destructive: bool,
    idempotent: bool,
    /// The raw `call_method` escape hatch, offered only when the server allows it.
    raw: bool,
}

impl ToolDef {
    fn listing(&self) -> Value {
        let mut annotations = Map::new();
        annotations.insert("title".to_owned(), json!(self.title));
        annotations.insert("readOnlyHint".to_owned(), json!(self.read_only));
        annotations.insert("openWorldHint".to_owned(), json!(false));
        if !self.read_only {
            annotations.insert("destructiveHint".to_owned(), json!(self.destructive));
            annotations.insert("idempotentHint".to_owned(), json!(self.idempotent));
        }
        json!({
            "name": self.name,
            "title": self.title,
            "description": self.description,
            "inputSchema": self.schema,
            "annotations": annotations,
        })
    }
}

fn tool(
    name: &'static str,
    title: &'static str,
    description: &'static str,
    schema: Value,
    read_only: bool,
    destructive: bool,
    idempotent: bool,
    raw: bool,
) -> ToolDef {
    ToolDef { name, title, description, schema, read_only, destructive, idempotent, raw }
}

fn object_schema(properties: Value, required: &[&str]) -> Value {
    let mut schema = json!({"type": "object", "properties": properties});
    if !required.is_empty() {
        schema["required"] = json!(required);
    }
    schema
}

fn str_prop() -> Value {
    json!({"type": "string"})
}

fn int_prop() -> Value {
    json!({"type": "integer"})
}

fn enum_prop(values: &[&str]) -> Value {
    json!({"type": "string", "enum": values})
}

fn enum_prop_desc(values: &[&str], description: &str) -> Value {
    json!({"type": "string", "enum": values, "description": description})
}

fn str_array_prop(max_items: usize) -> Value {
    json!({"type": "array", "items": {"type": "string"}, "minItems": 1, "maxItems": max_items})
}

fn bool_prop(description: &str) -> Value {
    json!({"type": "boolean", "description": description})
}

fn format_prop() -> Value {
    format_prop_with_default("png")
}

fn format_prop_with_default(default: &str) -> Value {
    json!({"type": "string", "enum": ["png", "jpeg"], "default": default,
           "description": "Image format. jpeg is much smaller than png."})
}

/// Crop bounds as [top, right, bottom, left], the pixels cropped from each side of a picture.
fn bounds_prop() -> Value {
    json!({"type": "array", "items": {"type": "integer", "minimum": 0}, "minItems": 4, "maxItems": 4,
           "description": "Crop bounds as [top, right, bottom, left]: how many pixels to crop from the top, right, bottom and left of the whole picture. The part kept starts at (left, top) and is (width - left - right) by (height - top - bottom) pixels: on a 400-wide picture, left 0 and right 100 keep 300 pixels of width."})
}

fn edge_prop(description: &str) -> Value {
    json!({"type": "integer", "minimum": 0, "description": description})
}

fn quality_prop() -> Value {
    json!({"type": "integer", "minimum": 1, "maximum": 100, "default": 85,
           "description": "Quality for jpeg; ignored for png."})
}

fn max_size_prop() -> Value {
    json!({"type": "integer", "minimum": 1, "maximum": 8192,
           "description": "Longest side in pixels. Larger pictures are shrunk, smaller ones are not enlarged."})
}


fn limit_prop() -> Value {
    json!({"type": "integer", "minimum": 1, "maximum": 500, "default": 100})
}

fn offset_prop() -> Value {
    json!({"type": "integer", "minimum": 0, "default": 0})
}

/// Every tool, in listing order.
fn tools() -> &'static [ToolDef] {
    static TOOLS: OnceLock<Vec<ToolDef>> = OnceLock::new();
    TOOLS.get_or_init(build_tools)
}

fn build_tools() -> Vec<ToolDef> {
    vec![
        tool("get_status", "Get status",
             "Orient yourself in one call: the folder shown, the selected file, the tab, and whether the viewer is open with what it shows.",
             object_schema(json!({}), &[]), true, false, false, false),
        tool("get_media_info", "Describe the viewed item",
             "Describe the picture or video in the viewer: directory, filename, dimensions (width and height), mime_type, whether it is a favourite, and its state: playing, position, duration, fps, speed, volume (percent), muted, repeat, slideshow, rotation, mirrored, zoom, fit. Fields that do not apply are null. Fails when the viewer is not open.",
             object_schema(json!({}), &[]), true, false, false, false),

        tool("get_screenshot", "Capture the viewer as shown",
             "Capture the picture or video frame the viewer shows, as shown. For a video the frame is cropped as the viewer crops it: to the picture found inside the black bars, or to the crop held for this file (for example one set with set_crop_bounds), narrowed to any crop aspect ratio in force, and further cropped to the zoom window when zoomed in; the answer's width, height and source_width/source_height are that cropped picture's size, not the whole frame's. For a picture no crop is applied: it is captured as the file has it, at its own size, whatever the zoom, pan, fit or turn. Subtitles are included as shown. jpeg by default, at quality 85 unless quality says otherwise; max_size shrinks the longest side and never enlarges. For the frame without those filters use get_screenshot_full, to crop the whole frame by pixels cropped from each side use get_screenshot_cropped. The answer's text also holds media metadata: directory, filename, width, height, position and duration by default (position and duration null for a picture); name others with metadata.",
             object_schema(json!({
                 "format": format_prop_with_default("jpeg"), "quality": quality_prop(), "max_size": max_size_prop(), "metadata": metadata_prop(),
             }), &[]), true, false, false, false),
        tool("get_screenshot_full", "Capture the whole frame",
             "Capture the picture or video frame the viewer shows whole, with none of the viewer's filters applied: no crop, scale, pan, turn, zoom or interpolation. For a video this is the frame as decoded and turned upright, so its width and height (source_width and source_height in the answer) are the size crop bounds (pixels cropped from each side) apply to; use it to see the whole frame before choosing bounds. jpeg by default, at quality 85 unless quality says otherwise; max_size shrinks the longest side and never enlarges. Subtitles are included as shown. The answer's text also holds media metadata: directory, filename, width, height, position and duration by default (position and duration null for a picture); name others with metadata.",
             object_schema(json!({
                 "format": format_prop_with_default("jpeg"), "quality": quality_prop(), "max_size": max_size_prop(), "metadata": metadata_prop(),
             }), &[]), true, false, false, false),
        tool("get_screenshot_cropped", "Capture part of the whole frame",
             "Capture the picture or video frame the viewer shows whole (as get_screenshot_full captures it, with none of the viewer's filters applied), cropped to bounds: [top, right, bottom, left], how many pixels to crop from the top, right, bottom and left of the whole picture. The crop is made before max_size shrinks the longest side (never enlarging). jpeg by default, at quality 85 unless quality says otherwise. The answer's text includes the bounds kept, and also holds media metadata: directory, filename, width, height, position and duration by default (position and duration null for a picture); name others with metadata. Subtitles are included as shown.",
             object_schema(json!({
                 "bounds": bounds_prop(),
                 "format": format_prop_with_default("jpeg"), "quality": quality_prop(), "max_size": max_size_prop(), "metadata": metadata_prop(),
             }), &["bounds"]), true, false, false, false),
        tool("get_screenshots_at", "Capture frames at timestamps",
             "Capture the video the viewer shows at each of `timestamps` (seconds from the start of the video: 94 is 1:34, 0 is the start, fractions allowed; at most 12), without seeking, pausing or otherwise disturbing the video in the viewer: the frames come from a separate player. Each frame is the whole frame as decoded and turned upright, with none of the viewer's filters applied (no crop, scale, pan, turn, zoom or interpolation), subtitles included as shown. A timestamp past the end captures the last frame; the text lists each frame's requested timestamp, the actual timestamp it is at, and its size, or its error where no frame could be captured; each image block also carries its timestamp and actual_timestamp. jpeg by default, at quality 85 unless quality says otherwise; max_size defaults to 1280 here, shrinking the longest side and never enlarging. The text also holds media metadata: directory, filename, width, height, position and duration by default (position and duration are the playback position now, not the timestamps captured); name others with metadata. Fails when the viewer shows a picture.",
             object_schema(json!({
                 "timestamps": {"type": "array", "items": {"type": "number", "minimum": 0}, "minItems": 1, "maxItems": 12,
                                "description": "Positions in the video to capture, in seconds from its start: 94 is 1:34 and 0 is the start. At most 12."},
                 "format": format_prop_with_default("jpeg"), "quality": quality_prop(),
                 "max_size": {"type": "integer", "minimum": 1, "maximum": 8192, "default": 1280,
                              "description": "Longest side in pixels. Defaults to 1280 here, to keep several frames a reasonable size; give 8192 for the frames at their own size. Larger pictures are shrunk, smaller ones are not enlarged."},
                 "metadata": metadata_prop(),
             }), &["timestamps"]), true, false, false, false),
        tool("get_thumbnails", "Get thumbnails",
             "Get the thumbnail images rsimgv has already made for files. A file without one is reported as missing; open its folder in rsimgv so thumbnails are made. The size is the largest cached thumbnail not above max_size.",
             object_schema(json!({
                 "paths": str_array_prop(MAX_THUMBNAILS),
                 "max_size": {"type": "integer", "minimum": 1, "maximum": 2048, "default": 256},
                 "format": format_prop(), "quality": quality_prop(),
             }), &["paths"]), true, false, false, false),
        tool("get_file_info", "Get file information",
             "Size, type, whether it is a favourite and media details (dimensions, duration, codec) for files. media_pending means the file has been queued: ask again shortly.",
             object_schema(json!({"paths": str_array_prop(MAX_METADATA_PATHS)}), &["paths"]), true, false, false, false),
        tool("get_file_state", "Get saved file state",
             "The state rsimgv saved for a file, such as where a video was left.",
             object_schema(json!({"path": str_prop()}), &["path"]), true, false, false, false),
        tool("list_favourites", "List favourites",
             "The files marked as favourites, which show a red heart in the browse view. Also available as the favourites:/// folder.",
             object_schema(json!({}), &[]), true, false, false, false),
        tool("get_favourites", "Get favourites",
             "Whether each of the given files is a favourite or not, in the order given. Lighter than get_file_info, which also reads each file's metadata.",
             object_schema(json!({"paths": str_array_prop(MAX_METADATA_PATHS)}), &["paths"]), true, false, false, false),
        tool("set_favourite", "Set favourites",
             "Make files favourites, or take them back. Leave favourite out to toggle each file.",
             object_schema(json!({"paths": str_array_prop(MAX_METADATA_PATHS), "favourite": {"type": "boolean"}}), &["paths"]),
             false, false, true, false),
        tool("get_history", "Get viewing history",
             "What rsimgv keeps of how a file has been watched, by its content hash: rating (1 to 100, or null when unrated), views, watched_seconds, plays (the time in seconds since the Unix epoch of each counted view), and for a video heat: the seconds played in each part of its length, and heat_part_seconds, how long each part is. Views and watched time count only visits that watched at least a quarter of a part.",
             object_schema(json!({"path": str_prop()}), &["path"]), true, false, false, false),
        tool("list_history", "List viewing history",
             "The viewing history of every file rsimgv has watched, newest first, most of what get_history reports but without the heat. query keeps only paths containing it. A file that was rated but never watched is not here, as it has no path on record.",
             object_schema(json!({
                 "query": {"type": "string", "description": "Keep paths containing this text, ignoring case."},
                 "limit": limit_prop(), "offset": offset_prop(),
             }), &[]), true, false, false, false),
        tool("list_files", "List files",
             "List the items the current tab shows, in its order, or a folder's contents from disk when path is given. media_only keeps pictures and videos (by file extension) and leaves out folders.",
             object_schema(json!({
                 "path": str_prop(),
                 "query": {"type": "string", "description": "Keep names containing this text, ignoring case."},
                 "media_only": {"type": "boolean", "default": false},
                 "limit": limit_prop(), "offset": offset_prop(),
             }), &[]), true, false, false, false),
        tool("search_files", "Search files",
             "Find files by name or attribute in a folder (the one shown by default). The query is the search bar's: keywords match part of a name, \"quotes\" match a whole name or type, and comparisons look like size>10M, modified>=2024-01-31, type=video/mp4, width>=1920, height<1080, fps=30, duration>1:30. All must match. width, height, fps and duration are known only for files rsimgv has read; metadata_pending counts the others, so repeat the search shortly if it is above 0.",
             object_schema(json!({
                 "query": str_prop(), "path": str_prop(),
                 "recursive": {"type": "boolean", "default": false},
                 "limit": {"type": "integer", "minimum": 1, "maximum": 1000, "default": 100},
             }), &["query"]), true, false, false, false),
        tool("get_marked_files", "Get marked files",
             "The items marked in the current tab's browse view, for actions that apply to the marked items.",
             object_schema(json!({}), &[]), true, false, false, false),
        tool("select_all", "Select all items",
             "Mark every item in the current tab's browse view. The cursor does not move. Use get_marked_files to read the marks afterwards.",
             object_schema(json!({}), &[]), false, false, true, false),
        tool("select_none", "Select no items",
             "Unmark every item in the current tab's browse view. The cursor does not move.",
             object_schema(json!({}), &[]), false, false, true, false),
        tool("select_range", "Select a range of items",
             "Mark the items from start to end in the current tab's browse view, in either order. Positions are 0-based in the order list_files shows them; a negative position counts back from the end. By default the range replaces the marks there were; with add, it is added to them. The cursor does not move.",
             object_schema(json!({
                 "start": int_prop(), "end": int_prop(),
                 "add": {"type": "boolean", "default": false,
                         "description": "Add the range to the items already marked instead of replacing them."},
             }), &["start", "end"]), false, false, true, false),
        tool("open_folder", "Open a folder", "Browse a folder in the current tab.",
             object_schema(json!({"path": str_prop()}), &["path"]), false, false, true, false),
        tool("navigate", "Navigate history",
             "Go back or forward in the folder history, or up to the parent folder, n times (default 1).",
             object_schema(json!({
                 "direction": enum_prop(&["back", "forward", "up"]),
                 "n": {"type": "integer", "minimum": 1, "maximum": 100, "default": 1},
             }), &["direction"]), false, false, false, false),
        tool("step_folder", "Step through folders",
             "Go to the next or previous folder in tree order. With media_only, skip folders without pictures or videos. path is null when there is no further folder.",
             object_schema(json!({
                 "direction": enum_prop(&["next", "previous"]),
                 "media_only": {"type": "boolean", "default": false},
             }), &["direction"]), false, false, false, false),
        tool("select_file", "Select a file",
             "Select an item in the current tab by name or path (file) or by position (index; negative counts from the end). Give exactly one. This selects; it does not open the item.",
             object_schema(json!({"file": str_prop(), "index": int_prop()}), &[]), false, false, true, false),
        tool("open_item", "Open the selected item",
             "Show the selected picture or video in the viewer. Does nothing if the viewer is already open.",
             object_schema(json!({}), &[]), false, false, true, false),
        tool("close_viewer", "Close the viewer", "Close the viewer and return to the browse view.",
             object_schema(json!({}), &[]), false, false, true, false),
        tool("toggle_sidebar", "Toggle sidebar panels",
             "Show, hide or toggle the sidebar and its companion panels. Give panel (sidebar, thumbnails, playlist or folder_tree) with shown to set it, or just panel to toggle it. Or give sidebar, thumbnails, playlist and/or folder_tree booleans to set several at once. With none of these, the main sidebar is toggled. thumbnails is the viewer's thumbnail bar (a setting, so it applies next time the viewer opens too); folder_tree is the folder tree section of the sidebar; playlist is the playlist panel beside the page. Returns every panel's state afterwards.",
             object_schema(json!({
                 "panel": enum_prop(&["sidebar", "thumbnails", "playlist", "folder_tree"]),
                 "shown": bool_prop("The state to set panel to. Left out, panel is toggled."),
                 "sidebar": bool_prop("Show the main sidebar."),
                 "thumbnails": bool_prop("Show the viewer's thumbnail bar."),
                 "playlist": bool_prop("Show the playlist panel."),
                 "folder_tree": bool_prop("Expand the folder tree section of the sidebar."),
             }), &[]), false, false, true, false),
        tool("list_tabs", "List tabs", "List the open tabs.",
             object_schema(json!({}), &[]), true, false, false, false),
        tool("open_tab", "Open a tab", "Open a folder in a new tab.",
             object_schema(json!({"path": str_prop(), "activate": {"type": "boolean"}}), &["path"]),
             false, false, false, false),
        tool("activate_tab", "Switch tab", "Switch to a tab by index (from 0) or id. Give one.",
             object_schema(json!({"index": int_prop(), "id": int_prop()}), &[]), false, false, true, false),
        tool("close_tab", "Close a tab", "Close a tab by index.",
             object_schema(json!({"index": int_prop()}), &["index"]), false, true, false, false),
        tool("list_bookmarks", "List bookmarks", "List bookmarked folders.",
             object_schema(json!({}), &[]), true, false, false, false),
        tool("add_bookmark", "Add a bookmark", "Bookmark a folder. The name defaults to the folder's own.",
             object_schema(json!({"path": str_prop(), "name": str_prop()}), &["path"]), false, false, true, false),
        tool("remove_bookmark", "Remove a bookmark", "Remove a folder's bookmark.",
             object_schema(json!({"path": str_prop()}), &["path"]), false, true, true, false),
        tool("viewer_navigate", "Move through the viewer",
             "Show the previous, next, first or last item of the folder (or of the playlist while the viewer shows it). Use get_status afterwards to see what is shown.",
             object_schema(json!({"to": enum_prop(&["previous", "next", "first", "last"])}), &["to"]),
             false, false, false, false),
        tool("image_view", "Zoom and fit a picture",
             "Zoom, fit mode and panning of a picture. Zoom and pan commands repeat `steps` times; zoom_reset puts the picture back as it was before it was zoomed. The fit commands set a mode; cycle_fit, toggle_upscaled and compare_upscaled switch state.",
             object_schema(json!({
                 "command": enum_prop(&["zoom_in", "zoom_out", "zoom_reset", "fit_window", "fit_width", "fit_height", "fill", "original", "cycle_fit", "pan_up", "pan_down", "pan_left", "pan_right", "toggle_upscaled", "compare_upscaled"]),
                 "steps": {"type": "integer", "minimum": 1, "maximum": MAX_STEPS, "default": 1},
             }), &["command"]), false, false, false, false),
        tool("transform_view", "Rotate or flip",
             "Turn or mirror the picture or video. set_rotation needs degrees (0, 90, 180 or 270, clockwise from how the file has it).",
             object_schema(json!({
                 "command": enum_prop(&["rotate_cw", "rotate_ccw", "flip_h", "flip_v", "set_rotation"]),
                 "degrees": {"type": "integer", "enum": [0, 90, 180, 270]},
             }), &["command"]), false, false, false, false),
        tool("video_playback", "Control video playback",
             "Play, pause or toggle play, move through the video, set or adjust the speed, repeat, mute or change the volume. play and pause read the viewer's playing state and do nothing when it already matches; play_pause toggles either way. seek is ABSOLUTE: value is the position in seconds from the start of the video, wherever playback is now (94 is 1:34, 0 is the start); seek_relative instead moves by that many seconds from the current position (negative goes back, clamped to the start and end). The seek and seek_relative tools do the same two things on their own. frame_step is likewise relative, in whole frames (negative steps back). set_speed takes a multiple of normal speed (0.05 to 16, 1 is normal); adjust_speed and volume take a percentage change (25 is 25% faster; negative lowers). direction, next or previous, is for chapter. target says whether volume changes the current video or the application.",
             object_schema(json!({
                 "command": enum_prop(&["play", "pause", "play_pause", "seek", "seek_relative", "frame_step", "chapter", "set_speed", "adjust_speed", "repeat", "mute", "volume"]),
                 "value": {"type": "number", "description": "For seek: the absolute position in seconds from the start (94 = 1:34, 0 = the start). For seek_relative: seconds to move from the current position (negative goes back). For frame_step: frames to step, relative to the current frame. For set_speed: a multiple of normal speed. For adjust_speed and volume: a percentage change."},
                 "target": enum_prop(&["video", "application"]),
                 "direction": enum_prop_desc(&["next", "previous"], "For chapter: the chapter to go to."),
             }), &["command"]), false, false, false, false),
        tool("seek", "Go to a position in the video",
             "Go to an absolute position in the video shown. `seconds` is that position measured FROM THE START of the video, in seconds (fractions allowed): seconds 94 goes to 1:34, seconds 150 goes to 2:30, and seconds 0 goes back to the start, wherever playback is now. To move forwards or backwards FROM the current position instead, use `seek_relative`. A position past the end goes to the end. Returns where playback landed, as `position` in seconds. Fails when the viewer is not open or shows a picture.",
             object_schema(json!({
                 "seconds": {"type": "number", "minimum": 0, "description": "Absolute position in seconds from the start of the video: 94 means 1:34 into the video and 0 is the start. To move relative to the current position, use seek_relative instead."},
             }), &["seconds"]), false, false, false, false),
        tool("seek_relative", "Seek forwards or backwards",
             "Move the playback position relative to where it is now. `seconds` is how far to move, in seconds (fractions allowed): seconds 30 moves 30 seconds FORWARD from the current position (from 1:04 it lands at 1:34), and seconds -10 moves 10 seconds BACK. It is a move, not a position: seek_relative 94 only passes 1:34 if playback was already at 0:00. The result is clamped to the start and end of the video. To go to a specific position from the start (for example 1:34, passed as seconds 94), use `seek` instead.",
             object_schema(json!({
                 "seconds": {"type": "number", "description": "Relative move in seconds from the current position: positive moves forwards, negative backwards, so 30 moves 30 seconds ahead from where playback is now and -10 moves 10 seconds back. The result is clamped to the start and end. For an absolute position from the start, use seek instead."},
             }), &["seconds"]), false, false, false, false),
        tool("set_crop_bounds", "Set a video's crop bounds",
             "Set the exact crop of the video shown: top, right, bottom and left are how many pixels to crop from the top, right, bottom and left of the whole frame (the video turned upright, before any crop). The picture kept starts at (left, top) and is (width - left - right) by (height - top - bottom) pixels: on a 400-wide video, left 0 and right 100 keep 300 pixels of width. The crop is held, so it is not detected again, and kept with the file. The kept rectangle's edges are rounded to even pixels, as the crop filter needs. bounds as [top, right, bottom, left] is also accepted. Fails when the viewer is closed or shows a picture.",
             object_schema(json!({
                 "top": edge_prop("Pixels to crop from the top of the whole frame."),
                 "right": edge_prop("Pixels to crop from the right of the whole frame."),
                 "bottom": edge_prop("Pixels to crop from the bottom of the whole frame."),
                 "left": edge_prop("Pixels to crop from the left of the whole frame."),
                 "bounds": bounds_prop(),
             }), &[]), false, false, true, false),
        tool("video_view", "Frame a video",
             "Zoom and pan a video, change its aspect ratio (set_aspect needs aspect; auto is the video's own), toggle crop detection (cycle_crop steps its shape, lock_crop holds the crop it has), the blurred backdrop or SVP interpolation, manage the settings that apply from a position on (timeline_set applies the video's turn, mirror, zoom, crop and speed from here; timeline_step goes to the next or previous such position), or make the frame shown now the video's thumbnail (set_thumbnail_frame).",
             object_schema(json!({
                 "command": enum_prop(&["zoom_in", "zoom_out", "zoom_reset", "pan_up", "pan_down", "pan_left", "pan_right", "toggle_crop", "cycle_crop", "lock_crop", "toggle_backdrop", "toggle_svp", "set_aspect", "cycle_aspect", "timeline_set", "timeline_remove", "timeline_clear", "timeline_step", "set_thumbnail_frame"]),
                 "aspect": enum_prop(&["auto", "4:3", "16:9", "9:16", "1:1", "3:2", "2:3", "21:9"]),
                 "direction": enum_prop_desc(&["next", "previous", "forward", "backward", "reset"], "For cycle_crop: forward, backward or reset. For timeline_step: next or previous."),
             }), &["command"]), false, false, false, false),
        tool("slideshow", "Slideshow",
             "Start, stop or toggle the slideshow, or switch its shuffle order (toggle_shuffle). start and stop read the viewer's slideshow state (as get_media_info reports it) and do nothing when it already matches; toggle runs either way. The shuffle order has no readback, so it can only be toggled.",
             object_schema(json!({"command": enum_prop(&["start", "stop", "toggle", "toggle_shuffle"])}), &["command"]),
             false, false, false, false),
        tool("playlist_control", "Control the playlist",
             "Show the playlist in the viewer (play), move through it, or switch its shuffle order (shuffle).",
             object_schema(json!({"command": enum_prop(&["play", "next", "previous", "first", "last", "shuffle"])}), &["command"]),
             false, false, false, false),
        tool("get_playlist", "Get the playlist",
             "The playlist in the order it plays in, with the position of the item it is on (current, from 0).",
             object_schema(json!({
                 "limit": {"type": "integer", "minimum": 1, "maximum": 500, "default": 100},
                 "offset": offset_prop(),
             }), &[]), true, false, false, false),
        tool("playlist_toggle_item", "Add or remove from the playlist",
             "Add the item the viewer shows (or, while browsing, the marked items or the one under the cursor) to the playlist, or remove it if it is there.",
             object_schema(json!({}), &[]), false, false, false, false),
        tool("add_to_playlist", "Add to the playlist",
             "Add one or more files to the end of the playlist. A folder adds every picture and video in and under it. Files already in the playlist are skipped. Returns how many were added and the new total.",
             object_schema(json!({"paths": str_array_prop(MAX_PLAYLIST_PATHS)}), &["paths"]), false, false, false, false),
        tool("remove_from_playlist", "Remove from the playlist",
             "Remove one or more files from the playlist. A folder removes everything in and under it. Returns how many were removed and the new total.",
             object_schema(json!({"paths": str_array_prop(MAX_PLAYLIST_PATHS)}), &["paths"]), false, false, true, false),
        tool("remove_from_playlist_by_position", "Remove a playlist item by position",
             "Remove the item at a position in the order get_playlist shows, 0-based; a negative position counts back from the end. Returns the position removed at, its path, and the new total.",
             object_schema(json!({"position": int_prop()}), &["position"]), false, false, false, false),
        tool("clear_playlist", "Clear the playlist",
             "Take every item off the playlist. The files stay where they are.",
             object_schema(json!({}), &[]), false, true, true, false),
        tool("save_playlist", "Save the playlist to a file",
             "Save the playlist to a file, in the format its extension names (m3u, m3u8, pls or xspf; a name with no extension becomes an .xspf file). Returns the file written and the playlist's total.",
             object_schema(json!({"path": str_prop()}), &["path"]), false, false, true, false),
        tool("load_playlist", "Load a playlist file",
             "Load a playlist file (m3u, m3u8, pls or xspf). With mode add (the default) its items are added to the end of the playlist; with replace the current playlist is discarded first (the files are not touched). Returns how many items it held, how many entries were left out for not being a picture or video rsimgv can open, and the new total.",
             object_schema(json!({
                 "path": str_prop(),
                 "mode": enum_prop_desc(&["add", "replace"], "add appends to the playlist; replace discards the current one first."),
             }), &["path"]), false, false, false, false),
        tool("rate_item", "Rate an item",
             "Give an item a rating of 1 to 5 stars, or take its rating away with 0 or by leaving stars unset. With path, that file is rated, by its viewing-history entry, wherever it is; without one, the item the viewer shows is rated, and the call fails when the viewer is not open. The rating is kept with the item's viewing history (get_history reports it scaled to 1 to 100) and shared with plugins such as Stash.",
             object_schema(json!({
                 "path": str_prop(),
                 "stars": {"type": ["integer", "null"], "minimum": 0, "maximum": 5,
                           "description": "1 to 5 stars. 0, null or leaving it out takes the rating away."},
             }), &[]), false, false, false, false),
        tool("describe_settings", "Describe settings",
             "List application settings with type, description, default and current value, optionally filtered by text in the key or description. Plugin settings and the remote control settings (including this server's own) are hidden.",
             object_schema(json!({
                 "query": str_prop(),
                 "limit": {"type": "integer", "minimum": 1, "maximum": 200, "default": 50},
             }), &[]), true, false, false, false),
        tool("get_setting", "Read a setting",
             "Read one application setting. Plugin settings and the remote control settings are not available.",
             object_schema(json!({"key": str_prop()}), &["key"]), true, false, false, false),
        tool("set_setting", "Change a setting",
             "Change an application setting; a null value resets it to its default. Settings that decide which plugins load, and the remote control settings including this server's own, are not available.",
             object_schema(json!({"key": str_prop(), "value": {}}), &["key"]), false, false, true, false),
        tool("show_message", "Show a message",
             "Show a message over the rsimgv window, for the person at the desktop. A persistent message stays until it is dismissed (dismiss_message); otherwise it goes away after seconds. dismissible chooses whether it has a close button. The result gives the message's id, for update_message and dismiss_message.",
             object_schema(json!({
                 "text": str_prop(),
                 "level": enum_prop(&["info", "success", "warning", "error", "plain"]),
                 "seconds": {"type": "number", "exclusiveMinimum": 0, "default": 4},
                 "position": enum_prop(&["top-left", "top-center", "top-right", "bottom-left", "bottom-center", "bottom-right"]),
                 "persistent": {"type": "boolean", "default": false,
                                "description": "Keep the message up until it is dismissed. Ignored seconds then."},
                 "dismissible": bool_prop("Whether the message has a close button. Left out, rsimgv's choice applies."),
             }), &["text"]), false, false, false, false),
        tool("update_message", "Update a message", "Change the text of a message that is still shown.",
             object_schema(json!({"id": int_prop(), "text": str_prop()}), &["id", "text"]), false, false, true, false),
        tool("dismiss_message", "Dismiss a message",
             "Take down one message shown over the window, or every message when id is left out.",
             object_schema(json!({"id": int_prop()}), &[]), false, true, true, false),
        tool("list_actions", "Find actions",
             "Find actions for run_action by text in the name, label or description, optionally limited to a scope. Includes plugin actions. value and target are null unless the action takes one: value gives its unit and range, target its choices. contexts lists the contexts the action can act in (global, browse, view, image, image-editor, video, playlist, tree), for run_action's context. Most things have a dedicated tool; use this for the rest.",
             object_schema(json!({
                 "query": str_prop(),
                 "scope": enum_prop(&["global", "browse", "view", "image", "image-editor", "video", "playlist", "tree"]),
                 "limit": {"type": "integer", "minimum": 1, "maximum": 200, "default": 50},
             }), &[]), true, false, false, false),
        tool("run_action", "Run an action",
             "Run an action by name (find it with list_actions). value is a number and target a string, for the few actions that take them. context names the context the action acts in, for actions whose effect depends on it (zoom.in enlarges the browse view's items in browse, the picture in image and the video in video). Plugin actions can take up to two minutes.",
             object_schema(json!({
                 "name": str_prop(),
                 "value": {"type": "number"},
                 "target": str_prop(),
                 "context": enum_prop(&["global", "browse", "view", "image", "image-editor", "video", "playlist", "tree"]),
             }), &["name"]), false, false, false, false),
        tool("list_plugins", "List plugins", "List the plugins rsimgv has loaded.",
             object_schema(json!({}), &[]), true, false, false, false),
        tool("call_method", "Call a host method",
             "Call any host method by name, as on the IPC socket (see src/services/remote.rs). It bypasses the limits the other tools apply. Off unless enabled in Preferences under Integration, MCP server.",
             object_schema(json!({"method": str_prop(), "params": {"type": "object"}}), &["method"]),
             false, true, false, true),
    ]
}
// Argument helpers ---------------------------------------------------------------------------
//
// These mirror the Python plugin's helpers: an absent or null argument is "not given", an empty
// required string and a wrongly typed value are tool errors with the same messages.

/// Whether a JSON value counts as present and true in the Python sense (not null, false, 0 or empty).
fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_some_and(|number| number != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

/// The argument `key`, when given (present and not null).
fn arg<'a>(args: &'a Value, key: &str) -> Option<&'a Value> {
    args.get(key).filter(|value| !value.is_null())
}

fn arg_string(args: &Value, key: &str, required: bool) -> ToolResult<Option<String>> {
    match arg(args, key) {
        None => {
            if required {
                Err(tool_error(format!("{key} is required")))
            } else {
                Ok(None)
            }
        }
        Some(Value::String(text)) if !text.is_empty() => Ok(Some(text.clone())),
        Some(_) => Err(tool_error(format!("{key} must be a non-empty string"))),
    }
}

fn arg_integer(
    args: &Value,
    key: &str,
    default: Option<i64>,
    minimum: Option<i64>,
    maximum: Option<i64>,
) -> ToolResult<Option<i64>> {
    let Some(value) = arg(args, key) else { return Ok(default) };
    let Some(number) = value.as_i64().filter(|_| !value.is_boolean()) else {
        return Err(tool_error(format!("{key} must be a whole number")));
    };
    if minimum.is_some_and(|minimum| number < minimum) || maximum.is_some_and(|maximum| number > maximum) {
        let shown = |bound: Option<i64>| bound.map_or_else(|| "None".to_owned(), |bound| bound.to_string());
        return Err(tool_error(format!("{key} must be between {} and {}", shown(minimum), shown(maximum))));
    }
    Ok(Some(number))
}

fn arg_number(args: &Value, key: &str, required: bool) -> ToolResult<Option<f64>> {
    match arg(args, key) {
        None => {
            if required {
                Err(tool_error(format!("{key} is required")))
            } else {
                Ok(None)
            }
        }
        Some(value) => value
            .as_f64()
            .filter(|_| !value.is_boolean())
            .map(Some)
            .ok_or_else(|| tool_error(format!("{key} must be a number"))),
    }
}

fn arg_bool(args: &Value, key: &str, default: bool) -> ToolResult<bool> {
    match arg(args, key) {
        None => Ok(default),
        Some(Value::Bool(flag)) => Ok(*flag),
        Some(_) => Err(tool_error(format!("{key} must be true or false"))),
    }
}

fn arg_choice(args: &Value, key: &str, choices: &[&str], required: bool) -> ToolResult<Option<String>> {
    match arg(args, key) {
        None if !required => Ok(None),
        Some(Value::String(text)) if choices.contains(&text.as_str()) => Ok(Some(text.clone())),
        _ => Err(tool_error(format!("{key} must be one of: {}", choices.join(", ")))),
    }
}

/// The given arguments among `keys`, as a JSON object (absent and null values left out).
fn pick(args: &Value, keys: &[&str]) -> Value {
    let mut picked = Map::new();
    for key in keys {
        if let Some(value) = arg(args, key) {
            picked.insert((*key).to_owned(), value.clone());
        }
    }
    Value::Object(picked)
}

fn arg_paths(args: &Value, limit: usize) -> ToolResult<Vec<String>> {
    let paths = args
        .get("paths")
        .and_then(Value::as_array)
        .filter(|paths| !paths.is_empty() && paths.iter().all(|path| path.as_str().is_some_and(|path| !path.is_empty())))
        .ok_or_else(|| tool_error("paths must be a non-empty list of paths"))?;
    if paths.len() > limit {
        return Err(tool_error(format!("at most {limit} paths per call")));
    }
    Ok(paths.iter().map(|path| path.as_str().expect("checked above").to_owned()).collect())
}

fn string_list(value: &Value) -> Vec<Value> {
    value.as_array().cloned().unwrap_or_default()
}

/// `value`'s entry for `key`, or null, as most host results are read.
fn field<'a>(value: &'a Value, key: &str) -> &'a Value {
    static NULL: Value = Value::Null;
    value.get(key).unwrap_or(&NULL)
}

fn field_string(value: &Value, key: &str) -> Option<String> {
    field(value, key).as_str().map(str::to_owned)
}

/// Whether `name` names a picture or video, by its file extension, as the Python plugin's
/// mimetypes check did.
fn is_media(name: &str) -> bool {
    let (content_type, _) = gio::content_type_guess(Some(std::path::Path::new(name)), None::<&[u8]>);
    gio::content_type_get_mime_type(&content_type)
        .is_some_and(|mime| mime.starts_with("image/") || mime.starts_with("video/"))
}

// Host access ---------------------------------------------------------------------

/// Runs host methods on the GTK main thread (over the IPC channel) and waits for the result.
#[derive(Clone)]
struct Host {
    calls: mpsc::Sender<Call>,
}

impl Host {
    fn call(&self, method: &str, params: Value) -> ToolResult<Value> {
        request(&self.calls, method, params, CALL_TIMEOUT).map_err(|error| {
            if error.code == "timeout" {
                tool_error(format!("{method} timed out"))
            } else {
                tool_error(error.message)
            }
        })
    }

    /// The host method's result, or None when it fails (for example, view.info with no viewer open).
    fn try_call(&self, method: &str, params: Value) -> Option<Value> {
        self.call(method, params).ok()
    }

    fn run_action(
        &self,
        name: &str,
        value: Option<f64>,
        target: Option<&str>,
        context: Option<&str>,
    ) -> ToolResult<Value> {
        if action_excluded(name, target) {
            return Err(tool_error(format!("{name} is not available over MCP")));
        }
        let mut params = json!({"name": name});
        if let Some(value) = value {
            params["value"] = json!(value);
        }
        if let Some(target) = target {
            params["target"] = json!(target);
        }
        if let Some(context) = context {
            params["context"] = json!(context);
        }
        let result = self.call("actions.run", params)?;
        let mut ran = json!({"ran": name});
        if truthy(&result) {
            ran["result"] = result;
        }
        Ok(ran)
    }

    fn current_path(&self) -> Value {
        self.try_call("window.info", json!({}))
            .map(|window| field(&window, "current_path").clone())
            .unwrap_or(Value::Null)
    }

    fn browse_item_paths(&self) -> ToolResult<Vec<Value>> {
        let listed = self.call("files.list", json!({}))?;
        let files = field(&listed, "files");
        let Some(files) = files.as_object() else { return Ok(Vec::new()) };
        Ok(files.values().map(|info| field(info, "path").clone()).collect())
    }

    fn set_browse_marks(&self, paths: Vec<Value>) -> ToolResult<Vec<Value>> {
        let marked = self.call("files.set_marked", json!({"paths": paths}))?;
        Ok(field(&marked, "marked").as_array().cloned().unwrap_or_default())
    }
}

// Tool handlers -------------------------------------------------------------------

/// The media fields a screenshot answer holds metadata for when none are named: the file's containing
/// folder and name, the frame size, and the playback position and duration (null for a picture).
const DEFAULT_METADATA_FIELDS: [&str; 6] = ["directory", "filename", "width", "height", "position", "duration"];
/// Every field get_media_info reports, the names the metadata argument accepts.
const METADATA_FIELDS: [&str; 20] = [
    "directory", "filename", "position", "duration", "width", "height", "fps", "speed", "mime_type",
    "favourite", "playing", "volume", "muted", "repeat", "slideshow", "rotation", "mirrored", "zoom",
    "fit", "scale",
];

fn metadata_prop() -> Value {
    json!({"type": "array", "items": {"type": "string"},
           "description": "Media metadata to include under metadata in the answer's text, by the names get_media_info reports them: directory (the file's containing folder), filename, width, height, position, duration, fps, speed, mime_type, favourite, playing, volume, muted, repeat, slideshow, rotation, mirrored, zoom, fit, scale. Default: directory, filename, width, height, position and duration. An empty list includes none. Fields that do not apply (position and duration for a picture, for example) are null."})
}

/// The metadata fields `args` asks for: the default fields when `metadata` is absent or null, the list
/// given (without repeats) when it is one, and an error for anything else or any name get_media_info has not.
fn arg_metadata(args: &Value) -> ToolResult<Vec<String>> {
    match args.get("metadata") {
        None | Some(Value::Null) => Ok(DEFAULT_METADATA_FIELDS.iter().map(|name| name.to_string()).collect()),
        Some(Value::Array(items)) => {
            let mut names: Vec<String> = Vec::new();
            for item in items {
                let Some(name) = item.as_str() else {
                    return Err(tool_error("metadata must be a list of metadata names"));
                };
                if !METADATA_FIELDS.contains(&name) {
                    return Err(tool_error(format!("no metadata named {name}; it must be one of: {}", METADATA_FIELDS.join(", "))));
                }
                if !names.iter().any(|named| named == name) {
                    names.push(name.to_owned());
                }
            }
            Ok(names)
        }
        Some(_) => Err(tool_error("metadata must be a list of metadata names")),
    }
}

/// The metadata `names` ask for, as get_media_info reports the item shown. No names needs no call.
fn metadata_object(host: &Host, names: &[String]) -> Value {
    if names.is_empty() {
        return json!({});
    }
    let info = host.try_call("view.info", json!({})).unwrap_or(Value::Null);
    let mut metadata = Map::new();
    for name in names {
        metadata.insert(name.clone(), field(&info, name).clone());
    }
    Value::Object(metadata)
}

/// A screenshot host result as tool output: the image block, then its details as text, `metadata` included.
fn screenshot_output(result: &Value, metadata: Value) -> ToolResult<ToolOutput> {
    if !truthy(field(result, "data")) {
        return Err(tool_error("the viewer has no picture to capture"));
    }
    let mut details = Map::new();
    for key in ["format", "width", "height", "source_width", "source_height"] {
        details.insert(key.to_owned(), field(result, key).clone());
    }
    if !field(result, "bounds").is_null() {
        details.insert("bounds".to_owned(), field(result, "bounds").clone());
    }
    details.insert("metadata".to_owned(), metadata);
    let details = text_block(&Value::Object(details));
    Ok(ToolOutput::Blocks(vec![
        json!({"type": "image", "data": field(result, "data"), "mimeType": field_string(result, "mime_type").unwrap_or_else(|| "image/png".to_owned())}),
        details,
    ]))
}

fn text_block(value: &Value) -> Value {
    json!({"type": "text", "text": serde_json::to_string_pretty(value).unwrap_or_default()})
}

fn render(output: ToolOutput) -> Value {
    match output {
        ToolOutput::Blocks(blocks) => json!({"content": blocks}),
        ToolOutput::Json(value) => json!({"content": [text_block(&value)], "structuredContent": value}),
    }
}

const SIDEBAR_PANELS: [&str; 4] = ["sidebar", "thumbnails", "playlist", "folder_tree"];
const PANEL_SETTINGS: [(&str, &str); 2] = [
    ("thumbnails", "viewer.thumbnail-bar.shown"),
    ("folder_tree", "window.sidebar.filesystem-expanded"),
];
const SCOPES: [&str; 8] = ["global", "browse", "view", "image", "image-editor", "video", "playlist", "tree"];

fn panel_setting(panel: &str) -> &'static str {
    PANEL_SETTINGS.iter().find(|(name, _)| *name == panel).map(|(_, key)| *key).unwrap_or("")
}

fn panel_shown(host: &Host, panel: &str) -> bool {
    if panel == "sidebar" || panel == "playlist" {
        let window = host.try_call("window.info", json!({})).unwrap_or(Value::Null);
        let key = if panel == "sidebar" { "show_sidebar" } else { "playlist_shown" };
        return truthy(field(&window, key));
    }
    let setting = host
        .try_call("settings.get", json!({"key": panel_setting(panel)}))
        .unwrap_or(Value::Null);
    truthy(field(&setting, "value"))
}

fn set_panel_shown(host: &Host, panel: &str, shown: bool) -> ToolResult<()> {
    match panel {
        "sidebar" => {
            host.call("window.set_show_sidebar", json!({"show": shown}))?;
        }
        "playlist" => {
            host.call("window.set_playlist_shown", json!({"show": shown}))?;
        }
        _ => {
            host.call("settings.set", json!({"key": panel_setting(panel), "value": shown}))?;
        }
    }
    Ok(())
}

const IMAGE_COMMANDS: &[(&str, (&str, Option<&str>))] = &[
    ("zoom_in", ("zoom.in", Some("center"))),
    ("zoom_out", ("zoom.out", Some("center"))),
    ("zoom_reset", ("zoom.reset", None)),
    ("fit_window", ("image.fit", Some("window"))),
    ("fit_width", ("image.fit", Some("width"))),
    ("fit_height", ("image.fit", Some("height"))),
    ("fill", ("image.fit", Some("fill"))),
    ("original", ("image.fit", Some("original"))),
    ("cycle_fit", ("image.fit-cycle", None)),
    ("pan_up", ("view.pan", Some("up"))),
    ("pan_down", ("view.pan", Some("down"))),
    ("pan_left", ("view.pan", Some("left"))),
    ("pan_right", ("view.pan", Some("right"))),
    ("toggle_upscaled", ("image.toggle-upscaled", None)),
    ("compare_upscaled", ("image.compare-upscaled", None)),
];

const VIDEO_VIEW_COMMANDS: &[(&str, (&str, Option<&str>))] = &[
    ("zoom_in", ("zoom.in", Some("center"))),
    ("zoom_out", ("zoom.out", Some("center"))),
    ("zoom_reset", ("zoom.reset", None)),
    ("pan_up", ("view.pan", Some("up"))),
    ("pan_down", ("view.pan", Some("down"))),
    ("pan_left", ("view.pan", Some("left"))),
    ("pan_right", ("view.pan", Some("right"))),
    ("toggle_crop", ("video.toggle-crop", None)),
    ("cycle_crop", ("video.cycle-crop-ratio", None)),
    ("lock_crop", ("video.lock-crop", None)),
    ("toggle_backdrop", ("video.toggle-backdrop", None)),
    ("toggle_svp", ("video.toggle-svp", None)),
    ("set_aspect", ("video.set-aspect", None)),
    ("cycle_aspect", ("video.cycle-aspect", None)),
    ("timeline_set", ("video.timeline-set", None)),
    ("timeline_remove", ("video.timeline-remove", None)),
    ("timeline_clear", ("video.timeline-clear", None)),
    ("timeline_step", ("video.timeline-step", None)),
    ("set_thumbnail_frame", ("video.set-thumbnail-frame", None)),
];

fn command_names(commands: &'static [(&'static str, (&'static str, Option<&'static str>))]) -> Vec<&'static str> {
    commands.iter().map(|(name, _)| *name).collect()
}

fn command_action<'a>(commands: &'a [(&'static str, (&'static str, Option<&'static str>))], command: &str) -> (&'static str, Option<&'static str>) {
    commands.iter().find(|(name, _)| *name == command).map(|(_, action)| *action).expect("choice checked")
}

/// Rejects a value, target or context the action does not take, or that is outside what it takes.
fn check_argument(
    host: &Host,
    name: &str,
    value: Option<f64>,
    target: Option<&str>,
    context: Option<&str>,
) -> ToolResult<()> {
    let listed = host.call("actions.list", json!({}))?;
    let actions = string_list(field(&listed, "actions"));
    let Some(action) = actions.iter().find(|action| field(action, "name").as_str() == Some(name)) else {
        return Ok(()); // The host reports an unknown action.
    };
    if let Some(value) = value {
        let info = field(action, "value");
        if info.is_null() {
            return Err(tool_error(format!("{name} does not take a value")));
        }
        let (min, max) = (field(info, "min").as_f64().unwrap_or(f64::MIN), field(info, "max").as_f64().unwrap_or(f64::MAX));
        if !(min..=max).contains(&value) {
            return Err(tool_error(format!(
                "value for {name} must be between {} and {} ({})",
                field(info, "min"),
                field(info, "max"),
                field_string(info, "unit").unwrap_or_default(),
            )));
        }
    }
    if let Some(target) = target {
        let info = field(action, "target");
        if info.is_null() {
            return Err(tool_error(format!("{name} does not take a target")));
        }
        let names: Vec<String> = string_list(field(info, "choices"))
            .iter()
            .filter_map(|choice| field_string(choice, "name"))
            .collect();
        if !names.iter().any(|choice| choice == target) {
            return Err(tool_error(format!("target for {name} must be one of: {}", names.join(", "))));
        }
    }
    if let Some(context) = context {
        let contexts: Vec<String> = string_list(field(action, "contexts"))
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect();
        if !contexts.iter().any(|candidate| candidate == context) {
            return Err(tool_error(format!(
                "{name} cannot act in the context {context}; it acts in: {}",
                contexts.join(", ")
            )));
        }
    }
    Ok(())
}

fn json_tool(value: Value) -> ToolResult<ToolOutput> {
    Ok(ToolOutput::Json(value))
}

/// Runs the tool `name` with JSON `args`. Err is the message for an isError tool result.
fn handle_tool(name: &str, args: &Value, host: &Host) -> ToolResult<ToolOutput> {
    match name {
        // Observe
        "get_status" => {
            let window = host.call("window.info", json!({}))?;
            let tab = host.try_call("tabs.current", json!({})).filter(|tab| tab.is_object()).unwrap_or_else(|| json!({}));
            let selected = host.try_call("files.selected", json!({})).unwrap_or(Value::Null);
            let viewer = host.try_call("view.info", json!({}));
            json_tool(json!({
                "folder": field(&window, "current_path"),
                "selected_file": field(&selected, "name"),
                "selected_index": field(&selected, "index"),
                "tab": tab,
                "show_sidebar": field(&window, "show_sidebar"),
                "playlist_shown": field(&window, "playlist_shown"),
                "viewer_open": viewer.is_some(),
                "viewer": viewer,
            }))
        }
        "get_media_info" => json_tool(host.call("view.info", json!({}))?),

        "get_screenshot" => {
            let metadata = metadata_object(&host, &arg_metadata(args)?);
            let mut params = pick(args, &["format", "quality", "max_size"]);
            if params.get("format").is_none() {
                params["format"] = json!("jpeg");
            }
            let result = host.call("view.screenshot", params)?;
            screenshot_output(&result, metadata)
        }
        "get_screenshot_full" => {
            let metadata = metadata_object(&host, &arg_metadata(args)?);
            let result = host.call("view.screenshot_full", pick(args, &["format", "quality", "max_size"]))?;
            screenshot_output(&result, metadata)
        }
        "get_screenshot_cropped" => {
            let metadata = metadata_object(&host, &arg_metadata(args)?);
            let result = host.call("view.screenshot_cropped", pick(args, &["bounds", "top", "right", "bottom", "left", "format", "quality", "max_size"]))?;
            screenshot_output(&result, metadata)
        }
        "get_screenshots_at" => {
            let metadata = metadata_object(&host, &arg_metadata(args)?);
            let mut params = pick(args, &["timestamps", "format", "quality", "max_size"]);
            if params.get("max_size").is_none() {
                params["max_size"] = json!(1280);
            }
            let result = host.call("view.screenshots_at", params)?;
            let mut listed = Vec::new();
            let mut blocks = Vec::new();
            for shot in string_list(field(&result, "screenshots")) {
                let mut entry = Map::new();
                for key in ["timestamp", "actual_timestamp", "format", "width", "height", "source_width", "source_height", "error"] {
                    if !field(&shot, key).is_null() {
                        entry.insert(key.to_owned(), field(&shot, key).clone());
                    }
                }
                listed.push(Value::Object(entry));
                if truthy(field(&shot, "data")) {
                    let mut block = json!({"type": "image", "data": field(&shot, "data"), "mimeType": field_string(&shot, "mime_type").unwrap_or_else(|| "image/jpeg".to_owned())});
                    // The frame's timestamps ride with its image, so the pairing survives clients that
                    // reorder or drop the text listing them.
                    for key in ["timestamp", "actual_timestamp"] {
                        if !field(&shot, key).is_null() {
                            block[key] = field(&shot, key).clone();
                        }
                    }
                    blocks.push(block);
                }
            }
            // The text lists the frames in the order their images follow it.
            let mut content = vec![text_block(&json!({"screenshots": listed, "metadata": metadata}))];
            content.extend(blocks);
            Ok(ToolOutput::Blocks(content))
        }
        "get_thumbnails" => {
            let mut params = pick(args, &["max_size", "format", "quality"]);
            params["paths"] = json!(arg_paths(args, MAX_THUMBNAILS)?);
            let listed = host.call("thumbnails.get", params)?;
            let mut blocks = Vec::new();
            let mut found = Vec::new();
            let mut missing = Vec::new();
            for item in string_list(field(&listed, "thumbnails")) {
                if truthy(field(&item, "data")) {
                    blocks.push(json!({"type": "image", "data": field(&item, "data"), "mimeType": field_string(&item, "mime_type").unwrap_or_else(|| "image/png".to_owned())}));
                    let mut entry = Map::new();
                    for key in ["path", "size", "width", "height", "format"] {
                        entry.insert(key.to_owned(), field(&item, key).clone());
                    }
                    found.push(Value::Object(entry));
                } else {
                    missing.push(field(&item, "path").clone());
                }
            }
            // The text lists the images in the order they follow it.
            let mut all = vec![text_block(&json!({"images": found, "missing": missing}))];
            all.extend(blocks);
            Ok(ToolOutput::Blocks(all))
        }
        "get_file_info" => {
            let result = host.call("metadata.get", json!({"paths": arg_paths(args, MAX_METADATA_PATHS)?}))?;
            json_tool(json!({"files": field(&result, "metadata")}))
        }
        "get_file_state" => json_tool(host.call("files.state", json!({"path": arg_string(args, "path", true)?}))?),
        "list_favourites" => json_tool(host.call("favourites.list", json!({}))?),
        "get_favourites" => json_tool(host.call("favourites.get", json!({"paths": arg_paths(args, MAX_METADATA_PATHS)?}))?),
        "set_favourite" => {
            let mut params = json!({"paths": arg_paths(args, MAX_METADATA_PATHS)?});
            // Presence of the key matters, not its value being non-null: an explicit null toggles to false.
            if args.get("favourite").is_some() {
                params["favourite"] = json!(truthy(args.get("favourite").expect("checked above")));
            }
            json_tool(host.call("favourites.set", params)?)
        }
        "get_history" => json_tool(host.call("history.get", json!({"path": arg_string(args, "path", true)?}))?),
        "list_history" => {
            let query = arg_string(args, "query", false)?.unwrap_or_default().to_lowercase();
            let limit = arg_integer(args, "limit", Some(100), Some(1), Some(500))?.expect("defaulted");
            let offset = arg_integer(args, "offset", Some(0), Some(0), None)?.expect("defaulted");
            let listed = host.call("history.list", json!({}))?;
            let mut history = string_list(field(&listed, "history"));
            if !query.is_empty() {
                history.retain(|entry| field_string(entry, "path").is_some_and(|path| path.to_lowercase().contains(&query)));
            }
            let total = history.len();
            let slice: Vec<Value> = history.into_iter().skip(offset as usize).take(limit as usize).collect();
            json_tool(json!({"total": total, "offset": offset, "history": slice}))
        }
        // Browse and select
        "list_files" => {
            let path = arg_string(args, "path", false)?;
            let query = arg_string(args, "query", false)?.unwrap_or_default().to_lowercase();
            let media_only = arg_bool(args, "media_only", false)?;
            let limit = arg_integer(args, "limit", Some(100), Some(1), Some(500))?.expect("defaulted");
            let offset = arg_integer(args, "offset", Some(0), Some(0), None)?.expect("defaulted");
            let params = match &path {
                Some(path) => json!({"path": path}),
                None => json!({}),
            };
            let listed = host.call("files.list", params)?;
            let empty = Map::new();
            let files_map = field(&listed, "files").as_object().unwrap_or(&empty);
            let mut files: Vec<Value> = Vec::new();
            for (name, info) in files_map {
                if !name.to_lowercase().contains(&query) {
                    continue;
                }
                if media_only && (truthy(field(info, "is_dir")) || !is_media(name)) {
                    continue;
                }
                let mut entry = json!({"name": name});
                if let Some(info) = info.as_object() {
                    // The name first, then the host's fields, as the Python plugin built them.
                    let mut merged = Map::new();
                    merged.insert("name".to_owned(), Value::String(name.clone()));
                    for (key, value) in info {
                        merged.insert(key.clone(), value.clone());
                    }
                    entry = Value::Object(merged);
                }
                files.push(entry);
            }
            let total = files.len();
            let folder = match &path {
                Some(path) => Value::String(path.clone()),
                None => host.current_path(),
            };
            let slice: Vec<Value> = files.into_iter().skip(offset as usize).take(limit as usize).collect();
            json_tool(json!({"path": folder, "total": total, "offset": offset, "files": slice}))
        }
        "search_files" => {
            let mut params = json!({"query": arg_string(args, "query", true)?, "recursive": arg_bool(args, "recursive", false)?});
            if let Some(path) = arg_string(args, "path", false)? {
                params["path"] = json!(path);
            }
            if let Some(limit) = arg_integer(args, "limit", None, Some(1), Some(1000))? {
                params["limit"] = json!(limit);
            }
            json_tool(host.call("files.search", params)?)
        }
        "get_marked_files" => json_tool(host.call("files.marked", json!({}))?),
        "select_all" => {
            let paths = host.browse_item_paths()?;
            let total = paths.len();
            let selected = host.set_browse_marks(paths)?;
            json_tool(json!({"selected": selected, "total": total}))
        }
        "select_none" => {
            let paths = host.browse_item_paths()?;
            let total = paths.len();
            let selected = host.set_browse_marks(Vec::new())?;
            json_tool(json!({"selected": selected, "total": total}))
        }
        "select_range" => {
            let start = arg_integer(args, "start", None, None, None)?;
            let end = arg_integer(args, "end", None, None, None)?;
            let (Some(start), Some(end)) = (start, end) else {
                return Err(tool_error("start and end are required"));
            };
            let paths = host.browse_item_paths()?;
            let total = paths.len() as i64;
            let resolve = |index: i64| -> ToolResult<i64> {
                let resolved = if index < 0 { index + total } else { index };
                if !(0..total).contains(&resolved) {
                    return Err(tool_error(format!("index {index} is out of range; the browse view has {total} items")));
                }
                Ok(resolved)
            };
            let (a, b) = (resolve(start)?, resolve(end)?);
            let (first, last) = (a.min(b), a.max(b));
            let mut wanted: Vec<Value> = paths[first as usize..=last as usize].to_vec();
            if arg_bool(args, "add", false)? {
                let marked = host.call("files.marked", json!({}))?;
                let mut combined = string_list(field(&marked, "paths"));
                for path in wanted.drain(..) {
                    if !combined.contains(&path) {
                        combined.push(path);
                    }
                }
                wanted = combined;
            }
            let selected = host.set_browse_marks(wanted)?;
            json_tool(json!({"range": [first, last], "selected": selected, "total": total}))
        }
        "open_folder" => {
            let path = arg_string(args, "path", true)?.expect("required checked");
            host.call("navigate.to", json!({"path": path}))?;
            json_tool(json!({"current_path": host.current_path()}))
        }
        "navigate" => {
            let direction = arg_choice(args, "direction", &["back", "forward", "up"], true)?.expect("required checked");
            let n = arg_integer(args, "n", Some(1), Some(1), Some(100))?.expect("defaulted");
            let result = host.call(&format!("navigate.{direction}"), json!({"n": n}))?;
            json_tool(json!({"moved": field(&result, "moved"), "current_path": host.current_path()}))
        }
        "step_folder" => {
            let direction = arg_choice(args, "direction", &["next", "previous"], true)?.expect("required checked");
            let method = if arg_bool(args, "media_only", false)? {
                format!("navigate.{direction}_media")
            } else {
                format!("navigate.{direction}")
            };
            json_tool(host.call(&method, json!({}))?)
        }
        "select_file" => {
            let file = arg_string(args, "file", false)?;
            let index = arg_integer(args, "index", None, None, None)?;
            if file.is_none() == index.is_none() {
                return Err(tool_error("give exactly one of file and index"));
            }
            match (file, index) {
                (Some(file), _) => json_tool(host.call("files.select", json!({"file": file}))?),
                (None, Some(index)) => json_tool(host.call("files.select_index", json!({"index": index}))?),
                _ => unreachable!("exactly one checked above"),
            }
        }
        "open_item" => {
            if host.try_call("view.info", json!({})).is_some() {
                return json_tool(json!({"viewer_open": true, "changed": false}));
            }
            host.run_action("win.toggle-viewer", None, None, None)?;
            json_tool(json!({"viewer_open": true, "changed": true}))
        }
        "close_viewer" => {
            if host.try_call("view.info", json!({})).is_none() {
                return json_tool(json!({"viewer_open": false, "changed": false}));
            }
            host.run_action("view.close", None, None, None)?;
            json_tool(json!({"viewer_open": false, "changed": true}))
        }
        "toggle_sidebar" => {
            let mut requested: Vec<(&'static str, bool)> = Vec::new();
            for panel in SIDEBAR_PANELS {
                if arg(args, panel).is_some() {
                    requested.push((panel, arg_bool(args, panel, false)?));
                }
            }
            let panel = arg_choice(args, "panel", &SIDEBAR_PANELS, false)?;
            let shown = if arg(args, "shown").is_some() { Some(arg_bool(args, "shown", false)?) } else { None };
            if let Some(panel) = panel {
                let panel: &'static str = SIDEBAR_PANELS.iter().find(|candidate| **candidate == panel).expect("choice checked");
                let wanted = shown.unwrap_or_else(|| !panel_shown(host, panel));
                requested.retain(|(name, _)| *name != panel);
                requested.push((panel, wanted));
            } else if shown.is_some() && requested.is_empty() {
                requested.push(("sidebar", shown.expect("checked above")));
            }
            if requested.is_empty() {
                requested.push(("sidebar", !panel_shown(host, "sidebar")));
            }
            for (name, wanted) in &requested {
                if panel_shown(host, name) != *wanted {
                    set_panel_shown(host, name, *wanted)?;
                }
            }
            let mut state = Map::new();
            for panel in SIDEBAR_PANELS {
                state.insert(panel.to_owned(), json!(panel_shown(host, panel)));
            }
            json_tool(Value::Object(state))
        }
        // Tabs and bookmarks
        "list_tabs" => json_tool(host.call("tabs.list", json!({}))?),
        "open_tab" => {
            let path = arg_string(args, "path", true)?.expect("required checked");
            json_tool(host.call("tabs.open", json!({"path": path, "activate": arg_bool(args, "activate", false)?}))?)
        }
        "activate_tab" => {
            let index = arg_integer(args, "index", None, None, None)?;
            let ident = arg_integer(args, "id", None, None, None)?;
            if index.is_none() == ident.is_none() {
                return Err(tool_error("give exactly one of index and id"));
            }
            match (index, ident) {
                (Some(index), _) => json_tool(host.call("tabs.activate", json!({"index": index}))?),
                (None, Some(ident)) => json_tool(host.call("tabs.activate", json!({"id": ident}))?),
                _ => unreachable!("exactly one checked above"),
            }
        }
        "close_tab" => {
            if args.get("index").is_none() {
                return Err(tool_error("index is required"));
            }
            let index = arg_integer(args, "index", None, None, None)?;
            json_tool(host.call("tabs.close", json!({"index": index}))?)
        }
        "list_bookmarks" => json_tool(host.call("bookmarks.list", json!({}))?),
        "add_bookmark" => {
            let path = arg_string(args, "path", true)?.expect("required checked");
            let name = arg_string(args, "name", false)?;
            json_tool(host.call("bookmarks.add", pick(&json!({"path": path, "name": name}), &["path", "name"]))?)
        }
        "remove_bookmark" => {
            json_tool(host.call("bookmarks.remove", json!({"path": arg_string(args, "path", true)?}))?)
        }
        // Viewer and playback
        "viewer_navigate" => {
            let to = arg_choice(args, "to", &["previous", "next", "first", "last"], true)?.expect("required checked");
            json_tool(host.run_action("view.step", None, Some(&to), None)?)
        }
        "image_view" => {
            let command = arg_choice(args, "command", &command_names(IMAGE_COMMANDS), true)?.expect("required checked");
            let steps = arg_integer(args, "steps", Some(1), Some(1), Some(MAX_STEPS))?.expect("defaulted");
            let (action, target) = command_action(IMAGE_COMMANDS, &command);
            // Zoom and pan act in the image's context, not wherever the desktop focus happens to be.
            let context = if matches!(action, "zoom.in" | "zoom.out" | "zoom.reset" | "view.pan") { Some("image") } else { None };
            // Only the accumulating commands (zoom in/out and pan) repeat; the rest run once, so
            // `steps` never cycles a fit mode or toggles an upscaled copy several times over.
            let repeating = matches!(command.as_str(), "zoom_in" | "zoom_out" | "pan_up" | "pan_down" | "pan_left" | "pan_right");
            let times = if repeating { steps } else { 1 };
            let mut result = Value::Null;
            for _ in 0..times {
                result = host.run_action(action, None, target, context)?;
            }
            let mut output = result.as_object().cloned().unwrap_or_default();
            output.insert("steps".to_owned(), json!(times));
            json_tool(Value::Object(output))
        }
        "transform_view" => {
            let commands = ["rotate_cw", "rotate_ccw", "flip_h", "flip_v", "set_rotation"];
            let command = arg_choice(args, "command", &commands, true)?.expect("required checked");
            match command.as_str() {
                "rotate_cw" => json_tool(host.run_action("view.rotate", Some(90.0), None, None)?),
                "rotate_ccw" => json_tool(host.run_action("view.rotate", Some(-90.0), None, None)?),
                "flip_h" => json_tool(host.run_action("view.flip", None, Some("horizontal"), None)?),
                "flip_v" => json_tool(host.run_action("view.flip", None, Some("vertical"), None)?),
                _ => {
                    let degrees = arg_integer(args, "degrees", None, None, None)?;
                    if !matches!(degrees, Some(0 | 90 | 180 | 270)) {
                        return Err(tool_error("degrees must be 0, 90, 180 or 270"));
                    }
                    json_tool(host.run_action("view.set-rotation", degrees.map(|degrees| degrees as f64), None, None)?)
                }
            }
        }
        "video_playback" => {
            let commands = ["play", "pause", "play_pause", "seek", "seek_relative", "frame_step", "chapter", "set_speed", "adjust_speed", "repeat", "mute", "volume"];
            let command = arg_choice(args, "command", &commands, true)?.expect("required checked");
            let needs_value = matches!(command.as_str(), "seek" | "seek_relative" | "frame_step" | "set_speed" | "adjust_speed" | "volume");
            let value = arg_number(args, "value", needs_value)?;
            let target = arg_choice(args, "target", &["video", "application"], false)?;
            if target.is_some() && command != "volume" {
                return Err(tool_error("target applies to volume only"));
            }
            let direction = arg_choice(args, "direction", &["next", "previous"], false)?;
            if direction.is_some() && command != "chapter" {
                return Err(tool_error("direction applies to chapter only"));
            }
            if command == "chapter" {
                let Some(direction) = direction else { return Err(tool_error("direction is required for chapter")) };
                return json_tool(host.run_action("video.chapter", None, Some(&direction), None)?);
            }
            if command == "play" || command == "pause" {
                let viewer = host.try_call("view.info", json!({})).unwrap_or(Value::Null);
                let Some(playing) = field(&viewer, "playing").as_bool() else {
                    return Err(tool_error("the viewer is not showing a video"));
                };
                if playing == (command == "play") {
                    return json_tool(json!({"playing": playing, "changed": false}));
                }
                let mut ran = host.run_action("video.play-pause", None, None, None)?;
                ran["changed"] = json!(true);
                return json_tool(ran);
            }
            if command == "seek" {
                let seconds = value.expect("required checked");
                if !(seconds.is_finite() && seconds >= 0.0) {
                    return Err(tool_error("value must be a number of 0 or more for seek: it is the position in seconds from the start"));
                }
                return json_tool(host.call("view.seek_to", json!({"seconds": seconds}))?);
            }
            let action = match command.as_str() {
                "seek_relative" => "video.seek",
                "frame_step" => "video.frame-seek",
                "set_speed" => "video.set-speed",
                "adjust_speed" => "video.adjust-speed",
                "repeat" => "video.repeat",
                "mute" => "video.mute",
                "volume" => "video.volume",
                _ => "video.play-pause",
            };
            json_tool(host.run_action(action, value, target.as_deref(), None)?)
        }
        "seek" => {
            let seconds = arg_number(args, "seconds", true)?.expect("required checked");
            if !(seconds.is_finite() && seconds >= 0.0) {
                return Err(tool_error("seconds must be a number of 0 or more"));
            }
            json_tool(host.call("view.seek_to", json!({"seconds": seconds}))?)
        }
        "seek_relative" => {
            let seconds = arg_number(args, "seconds", true)?.expect("required checked");
            json_tool(host.run_action("video.seek", Some(seconds), None, None)?)
        }
        "set_crop_bounds" => {
            let params = if args.get("bounds").is_some_and(|bounds| !bounds.is_null()) {
                json!({"bounds": args["bounds"].clone()})
            } else {
                let top = arg_integer(args, "top", None, Some(0), None)?.ok_or_else(|| tool_error("top is required"))?;
                let right = arg_integer(args, "right", None, Some(0), None)?.ok_or_else(|| tool_error("right is required"))?;
                let bottom = arg_integer(args, "bottom", None, Some(0), None)?.ok_or_else(|| tool_error("bottom is required"))?;
                let left = arg_integer(args, "left", None, Some(0), None)?.ok_or_else(|| tool_error("left is required"))?;
                json!({"top": top, "right": right, "bottom": bottom, "left": left})
            };
            json_tool(host.call("view.set_crop_bounds", params)?)
        }
        "video_view" => {
            let command = arg_choice(args, "command", &command_names(VIDEO_VIEW_COMMANDS), true)?.expect("required checked");
            let (action, base_target) = command_action(VIDEO_VIEW_COMMANDS, &command);
            let picked_target: Option<String> = if command == "set_aspect" {
                Some(arg_choice(args, "aspect", &["auto", "4:3", "16:9", "9:16", "1:1", "3:2", "2:3", "21:9"], true)?.expect("required checked"))
            } else if command == "cycle_crop" {
                Some(arg_choice(args, "direction", &["forward", "backward", "reset"], false)?.unwrap_or_else(|| "forward".to_owned()))
            } else if command == "timeline_step" {
                Some(arg_choice(args, "direction", &["next", "previous"], true)?.expect("required checked"))
            } else if arg(args, "direction").is_some() {
                return Err(tool_error("direction applies to cycle_crop and timeline_step only"));
            } else {
                None
            };
            let target = picked_target.as_deref().or(base_target);
            // Zoom and pan act in the video's context, not wherever the desktop focus happens to be.
            let context = if matches!(action, "zoom.in" | "zoom.out" | "zoom.reset" | "view.pan") { Some("video") } else { None };
            json_tool(host.run_action(action, None, target, context)?)
        }
        "slideshow" => {
            let command = arg_choice(args, "command", &["start", "stop", "toggle", "toggle_shuffle"], true)?.expect("required checked");
            if command == "toggle_shuffle" {
                return json_tool(host.run_action("view.toggle-slideshow-shuffle", None, None, None)?);
            }
            if command == "toggle" {
                return json_tool(host.run_action("view.toggle-slideshow", None, None, None)?);
            }
            let Some(viewer) = host.try_call("view.info", json!({})) else {
                return Err(tool_error("the viewer is not open"));
            };
            let running = truthy(field(&viewer, "slideshow"));
            if running == (command == "start") {
                return json_tool(json!({"slideshow": running, "changed": false}));
            }
            let mut ran = host.run_action("view.toggle-slideshow", None, None, None)?;
            ran["slideshow"] = json!(command == "start");
            ran["changed"] = json!(true);
            json_tool(ran)
        }
        // Playlist
        "playlist_control" => {
            let commands = ["play", "next", "previous", "first", "last", "shuffle"];
            let command = arg_choice(args, "command", &commands, true)?.expect("required checked");
            if command == "play" || command == "shuffle" {
                json_tool(host.run_action(&format!("playlist.{command}"), None, None, None)?)
            } else {
                json_tool(host.run_action("playlist.step", None, Some(&command), None)?)
            }
        }
        "get_playlist" => {
            let limit = arg_integer(args, "limit", Some(100), Some(1), Some(500))?.expect("defaulted");
            let offset = arg_integer(args, "offset", Some(0), Some(0), None)?.expect("defaulted");
            let playlist = host.call("playlist.get", json!({}))?;
            let mut out = playlist.as_object().cloned().unwrap_or_default();
            let items = string_list(field(&playlist, "items"));
            let slice: Vec<Value> = items.into_iter().skip(offset as usize).take(limit as usize).collect();
            out.insert("offset".to_owned(), json!(offset));
            out.insert("items".to_owned(), Value::Array(slice));
            json_tool(Value::Object(out))
        }
        "playlist_toggle_item" => json_tool(host.run_action("playlist.toggle", None, None, None)?),
        "add_to_playlist" => json_tool(host.call("playlist.add", json!({"paths": arg_paths(args, MAX_PLAYLIST_PATHS)?}))?),
        "remove_from_playlist" => json_tool(host.call("playlist.remove", json!({"paths": arg_paths(args, MAX_PLAYLIST_PATHS)?}))?),
        "remove_from_playlist_by_position" => {
            let position = arg_integer(args, "position", None, None, None)?;
            let Some(position) = position else {
                return Err(tool_error("position is required"));
            };
            let playlist = host.call("playlist.get", json!({}))?;
            let total = field(&playlist, "total").as_i64().unwrap_or(field(&playlist, "items").as_array().map_or(0, Vec::len) as i64);
            let index = if position < 0 { position + total } else { position };
            if !(0..total).contains(&index) {
                return Err(tool_error(format!("position {position} is out of range; the playlist has {total} items")));
            }
            let result = host.call("playlist.remove_at", json!({"index": index}))?;
            json_tool(json!({
                "position": index,
                "removed": field(&result, "removed"),
                "path": field(&result, "path"),
                "total": field(&result, "total").as_i64().map_or(total - 1, |total| total),
            }))
        }
        "clear_playlist" => json_tool(host.call("playlist.clear", json!({}))?),
        "save_playlist" => json_tool(host.call("playlist.save", json!({"path": arg_string(args, "path", true)?}))?),
        "load_playlist" => {
            let mode = arg_choice(args, "mode", &["add", "replace"], false)?.unwrap_or_else(|| "add".to_owned());
            let path = arg_string(args, "path", true)?.expect("required checked");
            json_tool(host.call("playlist.load", json!({"path": path, "replace": mode == "replace"}))?)
        }
        "rate_item" => {
            let raw_stars = args.get("stars");
            let stars: i64 = match raw_stars {
                None | Some(Value::Null) => 0,
                Some(Value::String(text)) if ["", "none", "clear", "unset"].contains(&text.to_lowercase().as_str()) => 0,
                _ => arg_integer(args, "stars", None, Some(0), Some(5))?.expect("checked non-null above"),
            };
            let path = arg_string(args, "path", false)?;
            let rating = if stars == 0 { Value::Null } else { json!(stars * 20) };
            if let Some(path) = path {
                let history = host.call("history.set", json!({"path": path, "rating": rating}))?;
                return json_tool(json!({
                    "path": path, "stars": stars,
                    "rating": field(&history, "rating"), "history": history,
                }));
            }
            let Some(viewer) = host.try_call("view.info", json!({})) else {
                return Err(tool_error("no path given and the viewer is not open"));
            };
            let target = if stars == 0 { "clear".to_owned() } else { stars.to_string() };
            let mut ran = host.run_action("item.rate", None, Some(&target), None)?;
            ran["filename"] = field(&viewer, "filename").clone();
            ran["stars"] = json!(stars);
            ran["rating"] = rating;
            json_tool(ran)
        }
        // Settings and messages
        "describe_settings" => {
            let query = arg_string(args, "query", false)?.unwrap_or_default().to_lowercase();
            let limit = arg_integer(args, "limit", Some(50), Some(1), Some(200))?.expect("defaulted");
            let listed = host.call("settings.describe", json!({}))?;
            let settings: Vec<Value> = string_list(field(&listed, "settings"))
                .into_iter()
                .filter(|setting| {
                    let key = field_string(setting, "key").unwrap_or_default();
                    if setting_excluded(&key) {
                        return false;
                    }
                    query.is_empty()
                        || key.to_lowercase().contains(&query)
                        || field_string(setting, "description").unwrap_or_default().to_lowercase().contains(&query)
                })
                .collect();
            let total = settings.len();
            let slice: Vec<Value> = settings.into_iter().take(limit as usize).collect();
            json_tool(json!({"total": total, "settings": slice}))
        }
        "get_setting" => {
            let key = arg_string(args, "key", true)?.expect("required checked");
            if setting_excluded(&key) {
                return Err(tool_error(format!("{key} is not available over MCP")));
            }
            json_tool(host.call("settings.get", json!({"key": key}))?)
        }
        "set_setting" => {
            let key = arg_string(args, "key", true)?.expect("required checked");
            if setting_excluded(&key) {
                return Err(tool_error(format!("{key} is not available over MCP")));
            }
            let value = args.get("value").cloned().unwrap_or(Value::Null);
            json_tool(host.call("settings.set", json!({"key": key, "value": value}))?)
        }
        "show_message" => {
            let mut params = json!({"text": arg_string(args, "text", true)?});
            if let Some(extra) = pick(args, &["level", "position"]).as_object() {
                for (key, value) in extra {
                    params[key] = value.clone();
                }
            }
            for flag in ["persistent", "dismissible"] {
                if arg(args, flag).is_some() {
                    params[flag] = json!(arg_bool(args, flag, false)?);
                }
            }
            if let Some(seconds) = arg_number(args, "seconds", false)? {
                if seconds <= 0.0 {
                    return Err(tool_error("seconds must be above 0"));
                }
                params["seconds"] = json!(seconds);
            }
            json_tool(host.call("messages.show", params)?)
        }
        "update_message" => {
            let ident = arg_integer(args, "id", None, None, None)?;
            let Some(ident) = ident else { return Err(tool_error("id is required")) };
            let text = arg_string(args, "text", true)?.expect("required checked");
            json_tool(host.call("messages.update", json!({"id": ident, "text": text}))?)
        }
        "dismiss_message" => {
            let ident = arg_integer(args, "id", None, None, None)?;
            let params = match ident {
                Some(ident) => json!({"id": ident}),
                None => json!({}),
            };
            json_tool(host.call("messages.dismiss", params)?)
        }
        // Discovery and the escape hatches
        "list_actions" => {
            let query = arg_string(args, "query", false)?.unwrap_or_default().to_lowercase();
            let scope = arg_choice(args, "scope", &SCOPES, false)?;
            let limit = arg_integer(args, "limit", Some(50), Some(1), Some(200))?.expect("defaulted");
            let listed = host.call("actions.list", json!({}))?;
            let mut actions: Vec<Value> = Vec::new();
            for action in string_list(field(&listed, "actions")) {
                let name = field_string(&action, "name").unwrap_or_default();
                if action_excluded(&name, None) {
                    continue;
                }
                if let Some(scope) = &scope {
                    let contexts = string_list(field(&action, "contexts"));
                    let in_scope = field_string(&action, "scope").is_some_and(|value| value == *scope)
                        || contexts.iter().any(|context| context.as_str() == Some(scope.as_str()));
                    if !in_scope {
                        continue;
                    }
                }
                if !query.is_empty()
                    && !["name", "label", "description"].iter().any(|key| {
                        field_string(&action, key).unwrap_or_default().to_lowercase().contains(&query)
                    })
                {
                    continue;
                }
                let mut projected = Map::new();
                for key in ["name", "label", "description", "scope", "contexts", "value", "target"] {
                    projected.insert(key.to_owned(), field(&action, key).clone());
                }
                actions.push(Value::Object(projected));
            }
            let total = actions.len();
            let slice: Vec<Value> = actions.into_iter().take(limit as usize).collect();
            json_tool(json!({"total": total, "actions": slice}))
        }
        "run_action" => {
            let name = arg_string(args, "name", true)?.expect("required checked");
            let value = arg_number(args, "value", false)?;
            let target = arg_string(args, "target", false)?;
            let context = arg_choice(args, "context", &SCOPES, false)?;
            if value.is_some() || target.is_some() || context.is_some() {
                check_argument(host, &name, value, target.as_deref(), context.as_deref())?;
            }
            json_tool(host.run_action(&name, value, target.as_deref(), context.as_deref())?)
        }
        "list_plugins" => {
            let result = host.call("plugins.list", json!({}))?;
            if result.is_object() {
                json_tool(result)
            } else {
                json_tool(json!({"plugins": result}))
            }
        }
        "call_method" => {
            let method = arg_string(args, "method", true)?.expect("required checked");
            let raw = args.get("params").cloned().unwrap_or(Value::Null);
            let params = if !truthy(&raw) {
                json!({})
            } else if raw.is_object() {
                raw
            } else {
                return Err(tool_error("params must be an object"));
            };
            json_tool(host.call(&method, params)?)
        }
        _ => Err(tool_error(format!("unknown tool {name}"))),
    }
}
// The server ----------------------------------------------------------------------

/// One running MCP listener: the thread accepting its connections, stopped by `stop`.
struct Listener {
    stop: Arc<AtomicBool>,
    thread: JoinHandle<()>,
}

/// The running MCP server. `apply` stops it and starts it again from a config, so a settings change
/// takes effect at once. Calls to the host arrive on the channel the server was made with.
pub struct Server {
    calls: mpsc::Sender<Call>,
    listener: Option<Listener>,
}

impl Server {
    pub fn new(calls: mpsc::Sender<Call>) -> Self {
        Self { calls, listener: None }
    }

    /// Stops the server, then starts it on `config`'s address and port when enabled. A server that
    /// cannot start (a non-loopback address with no token, or a port already in use) is reported and
    /// left off; the rest of the application runs either way.
    pub fn apply(&mut self, config: &Config) {
        self.stop();
        if !config.enabled {
            return;
        }
        let bind = config.bind_address.trim();
        let bind = if bind.is_empty() { "127.0.0.1" } else { bind };
        if !is_loopback_address(bind) && config.token.is_empty() {
            eprintln!("rsimgv: the MCP server is not running: set an access token before listening on {bind}");
            return;
        }
        let listener = match TcpListener::bind((bind, config.port)) {
            Ok(listener) => listener,
            Err(error) => {
                eprintln!("rsimgv: could not open the MCP server on {bind}:{}: {error}", config.port);
                return;
            }
        };
        if let Err(error) = listener.set_nonblocking(true) {
            eprintln!("rsimgv: could not open the MCP server on {bind}:{}: {error}", config.port);
            return;
        }
        eprintln!("rsimgv: MCP server listening on http://{bind}:{}/mcp", config.port);
        let config = Arc::new(config.clone());
        let host = Host { calls: self.calls.clone() };
        let stop = Arc::new(AtomicBool::new(false));
        let accepting = stop.clone();
        let thread = std::thread::spawn(move || {
            while !accepting.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let host = host.clone();
                        let config = config.clone();
                        // A connection is served on its own thread, which may outlive the listener
                        // when the server is restarted: like the Python plugin's daemon threads, it
                        // finishes its request (the host channel outlives both) and then ends.
                        std::thread::spawn(move || serve_connection(stream, host, config));
                    }
                    // Nothing is waiting (or accept failed); look again after a moment, so a stop is noticed.
                    Err(_) => std::thread::sleep(ACCEPT_POLL),
                }
            }
        });
        self.listener = Some(Listener { stop, thread });
    }

    /// Stops the listener, freeing its port before the next `apply` binds it again. Connections being
    /// served are left to finish their request on their own threads.
    pub fn stop(&mut self) {
        if let Some(listener) = self.listener.take() {
            listener.stop.store(true, Ordering::SeqCst);
            let _ = listener.thread.join();
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Whether `address` is this machine only: "localhost", or a loopback IP address.
fn is_loopback_address(address: &str) -> bool {
    address == "localhost" || address.parse::<IpAddr>().is_ok_and(|address| address.is_loopback())
}

/// Serves one connection: each request on it is answered in turn until the client closes it, asks to
/// close, or one of the reads or writes times out.
fn serve_connection(stream: TcpStream, host: Host, config: Arc<Config>) {
    let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
    let mut reader = BufReader::new(stream);
    while serve_one(&mut reader, &host, &config) {}
}

/// Serves one HTTP request from `reader`, answering it on the same stream. Returns whether the
/// connection stays open for another request. Only POST /mcp is served; anything that has not been
/// read (an unauthenticated or oversized request) closes the connection behind its answer.
fn serve_one(reader: &mut BufReader<TcpStream>, host: &Host, config: &Config) -> bool {
    let request_line = match read_line_capped(reader, MAX_LINE) {
        Ok(LineRead::Line(line)) => line,
        _ => return false,
    };
    if request_line.trim().is_empty() {
        return true;
    }
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or_default().to_owned();
    let target = parts.next().unwrap_or_default().to_owned();
    let version = parts.next().unwrap_or_default().to_owned();

    let mut headers: Vec<(String, String)> = Vec::new();
    let mut headers_too_large = false;
    let mut header_bytes = 0usize;
    loop {
        let header = match read_line_capped(reader, MAX_HEADER_BYTES) {
            Ok(LineRead::Line(header)) => header,
            Ok(LineRead::End) => break,
            Ok(LineRead::TooLong) => {
                headers_too_large = true;
                break;
            }
            Err(_) => return false,
        };
        if header.trim().is_empty() {
            break;
        }
        header_bytes += header.len();
        if headers.len() >= MAX_HEADERS || header_bytes > MAX_HEADER_BYTES {
            headers_too_large = true;
            break;
        }
        if let Some((name, value)) = header.split_once(':') {
            headers.push((name.trim().to_ascii_lowercase(), value.trim().to_owned()));
        }
    }
    let header = |name: &str| headers.iter().find(|(candidate, _)| candidate == name).map(|(_, value)| value.as_str());
    let connection = header("connection").unwrap_or_default().to_ascii_lowercase();
    let close_after = connection.contains("close")
        || (version == "HTTP/1.0" && !connection.contains("keep-alive"));

    if headers_too_large {
        respond(reader.get_mut(), "431 Request Header Fields Too Large", "text/plain", b"the request headers are too large\n", &[], true);
        return false;
    }
    if method != "POST" {
        respond(reader.get_mut(), "405 Method Not Allowed", "text/plain", b"", &[("Allow", "POST")], true);
        return false;
    }
    // A refused request's body is read and thrown away before answering and closing: closing a
    // socket with unread input can reset the connection and lose the answer just sent.
    if !allowed(&headers, config) {
        drain_body(reader, &headers);
        respond(reader.get_mut(), "403 Forbidden", "text/plain", b"forbidden", &[], true);
        return false;
    }
    if target.split('?').next().unwrap_or_default() != "/mcp" {
        drain_body(reader, &headers);
        respond(reader.get_mut(), "404 Not Found", "text/plain", b"not found", &[], true);
        return false;
    }
    let length: i64 = header("content-length").and_then(|value| value.parse().ok()).unwrap_or(0);
    if !(0 < length && (length as usize) <= MAX_BODY) {
        respond(reader.get_mut(), "400 Bad Request", "text/plain", b"bad request", &[], true);
        return false;
    }
    if header("expect").is_some_and(|expect| expect.to_ascii_lowercase().contains("100-continue")) {
        if reader.get_mut().write_all(b"HTTP/1.1 100 Continue\r\n\r\n").is_err() {
            return false;
        }
    }
    let mut body = vec![0u8; length as usize];
    if reader.read_exact(&mut body).is_err() {
        return false;
    }
    let message: Value = match serde_json::from_slice(&body) {
        Ok(message) => message,
        Err(_) => {
            let payload = json!({"jsonrpc": "2.0", "id": Value::Null,
                                 "error": {"code": -32700, "message": "parse error"}});
            return reply(reader.get_mut(), &payload, close_after);
        }
    };
    match dispatch_message(&message, host, config) {
        Some(payload) => reply(reader.get_mut(), &payload, close_after),
        None => {
            respond(reader.get_mut(), "202 Accepted", "text/plain", b"", &[], close_after);
            !close_after
        }
    }
}

/// Reads and throws away a request body of a known, acceptable length, as `serve_one` does before
/// refusing a request without a token or for a wrong path.
fn drain_body(reader: &mut BufReader<TcpStream>, headers: &[(String, String)]) {
    let Some(length) = headers
        .iter()
        .find(|(name, _)| name == "content-length")
        .and_then(|(_, value)| value.parse::<usize>().ok())
        .filter(|length| *length <= MAX_BODY)
    else {
        return;
    };
    let mut sink = vec![0u8; length];
    let _ = reader.read_exact(&mut sink);
}

/// Writes one JSON-RPC payload as the 200 answer, and says whether the connection stays open.
fn reply(stream: &mut TcpStream, payload: &Value, close_after: bool) -> bool {
    respond(stream, "200 OK", "application/json", payload.to_string().as_bytes(), &[], close_after);
    !close_after
}

/// Writes one HTTP response. `close_after` puts a Connection: close header on it.
fn respond(
    stream: &mut TcpStream,
    status: &str,
    content_type: &str,
    body: &[u8],
    extra: &[(&str, &str)],
    close_after: bool,
) {
    let mut head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n",
        body.len()
    );
    for (name, value) in extra {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    if close_after {
        head.push_str("Connection: close\r\n");
    }
    head.push_str("\r\n");
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body);
    let _ = stream.flush();
}

/// Whether a request may use the server. With a token (which any non-loopback listen address
/// requires), the client must present it as a bearer token, and Host and Origin need no check.
/// Without one the server is loopback-only, so a foreign Host or Origin (a browser on another
/// site, or DNS rebinding) is refused.
fn allowed(headers: &[(String, String)], config: &Config) -> bool {
    let header = |name: &str| headers.iter().find(|(candidate, _)| candidate == name).map(|(_, value)| value.as_str());
    if !config.token.is_empty() {
        let presented = header("authorization").unwrap_or_default();
        return bearer_token(&format!("Authorization: {presented}"))
            .is_some_and(|given| token_matches(given, &config.token));
    }
    if !LOCAL_HOSTS.contains(&hostname_of(header("host").unwrap_or_default()).as_str()) {
        return false;
    }
    match header("origin") {
        Some(origin) => LOCAL_HOSTS.contains(&origin_hostname(origin).as_str()),
        None => true,
    }
}

/// The host name in a Host header value, lowercased and without its port: "example.test:8765"
/// gives "example.test", "[::1]:8765" gives "::1".
fn hostname_of(authority: &str) -> String {
    let authority = authority.trim().rsplit('@').next().unwrap_or_default();
    if let Some(rest) = authority.strip_prefix('[') {
        rest.split(']').next().unwrap_or_default().to_ascii_lowercase()
    } else {
        authority.split(':').next().unwrap_or_default().to_ascii_lowercase()
    }
}

/// The host name an Origin header names, or empty when it names none (as a sandboxed document's
/// "null" origin does).
fn origin_hostname(origin: &str) -> String {
    match origin.trim().split_once("://") {
        Some((_, rest)) => hostname_of(rest.split('/').next().unwrap_or_default()),
        None => String::new(),
    }
}

// JSON-RPC ------------------------------------------------------------------------

fn tool_enabled(tool: &ToolDef, config: &Config) -> bool {
    if config.read_only && !tool.read_only {
        return false;
    }
    config.allow_raw_methods || !tool.raw
}

/// How a JSON value reads in the Python plugin's error messages for a missing or mistyped name.
fn python_display(value: &Value) -> String {
    match value {
        Value::Null => "None".to_owned(),
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// Handles one JSON-RPC message. Returns the response to send, or None for a notification (a message
/// with no id), which is answered with a bare 202.
fn dispatch(message: &Value, host: &Host, config: &Config) -> Option<Value> {
    let Some(message) = message.as_object() else {
        return Some(json!({"jsonrpc": "2.0", "id": Value::Null,
                           "error": {"code": -32600, "message": "invalid request"}}));
    };
    let ident = message.get("id").filter(|ident| !ident.is_null())?;
    let method_value = message.get("method").cloned().unwrap_or(Value::Null);
    let method = method_value.as_str().unwrap_or_default();
    let raw_params = message.get("params").cloned().unwrap_or(Value::Null);
    let params = if truthy(&raw_params) { raw_params } else { json!({}) };

    let outcome: Result<Value, String> = match method {
        "initialize" => {
            let requested = params.get("protocolVersion").and_then(Value::as_str);
            let version = PROTOCOL_VERSIONS
                .iter()
                .find(|version| Some(**version) == requested)
                .unwrap_or(&PROTOCOL_VERSIONS[0]);
            Ok(json!({
                "protocolVersion": version,
                "capabilities": {"tools": {"listChanged": false}},
                "serverInfo": {"name": "rsimgv", "version": env!("CARGO_PKG_VERSION")},
                "instructions": "Controls the rsimgv media viewer and file explorer. Start with get_status. Use list_actions and run_action for anything without its own tool.",
            }))
        }
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({
            "tools": tools().iter().filter(|tool| tool_enabled(tool, config)).map(ToolDef::listing).collect::<Vec<_>>(),
        })),
        "tools/call" => call_tool(&params, host, config),
        _ => {
            return Some(json!({"jsonrpc": "2.0", "id": ident,
                               "error": {"code": -32601, "message": format!("unknown method {}", python_display(&method_value))}}));
        }
    };
    Some(match outcome {
        Ok(result) => json!({"jsonrpc": "2.0", "id": ident, "result": result}),
        Err(message) => json!({"jsonrpc": "2.0", "id": ident, "error": {"code": -32603, "message": message}}),
    })
}

/// Handles one message, which may be a batch (an array). A batch of only notifications, and an empty
/// batch, answer None (a bare 202), as in the Python plugin.
fn dispatch_message(message: &Value, host: &Host, config: &Config) -> Option<Value> {
    match message {
        Value::Array(batch) => {
            let responses: Vec<Value> = batch.iter().filter_map(|message| dispatch(message, host, config)).collect();
            if responses.is_empty() {
                None
            } else {
                Some(Value::Array(responses))
            }
        }
        _ => dispatch(message, host, config),
    }
}

/// Runs one tools/call: an unknown or disabled tool is a protocol error, a failing tool an isError
/// tool result, as in the Python plugin.
fn call_tool(params: &Value, host: &Host, config: &Config) -> Result<Value, String> {
    let name_value = params.get("name").cloned().unwrap_or(Value::Null);
    let name = name_value.as_str().unwrap_or_default();
    let Some(tool) = tools().iter().find(|tool| tool.name == name).filter(|tool| tool_enabled(tool, config)) else {
        return Err(format!("unknown tool {}", python_display(&name_value)));
    };
    let raw_args = params.get("arguments").cloned().unwrap_or(Value::Null);
    let args = if !truthy(&raw_args) {
        json!({})
    } else if raw_args.is_object() {
        raw_args
    } else {
        return Err("arguments must be an object".to_owned());
    };
    Ok(match handle_tool(tool.name, &args, host) {
        Ok(output) => render(output),
        Err(message) => json!({"content": [{"type": "text", "text": message}], "isError": true}),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn excluded_actions_and_targets_stay_out() {
        assert!(action_excluded("app.quit", None));
        assert!(action_excluded("cursor.down", None));
        assert!(action_excluded("browse.cursor-down", None));
        assert!(action_excluded("zoom.in", Some("pointer")));
        assert!(action_excluded("zoom.out", Some("pointer")));
        assert!(!action_excluded("zoom.in", Some("center")));
        assert!(!action_excluded("video.seek", None));
        assert!(!action_excluded("win.toggle-fullscreen", None));
    }

    #[test]
    fn plugin_and_remote_settings_stay_out() {
        assert!(setting_excluded("plugins.enabled"));
        assert!(setting_excluded("remote.mcp.token"));
        assert!(setting_excluded("remote.socket.path"));
        assert!(!setting_excluded("browse.media-only"));
        assert!(!setting_excluded("viewer.thumbnail-bar.shown"));
    }

    #[test]
    fn loopback_addresses_are_recognised() {
        assert!(is_loopback_address("127.0.0.1"));
        assert!(is_loopback_address("127.0.0.2"));
        assert!(is_loopback_address("::1"));
        assert!(is_loopback_address("localhost"));
        assert!(!is_loopback_address("0.0.0.0"));
        assert!(!is_loopback_address("192.168.1.10"));
        assert!(!is_loopback_address("example.test"));
    }

    #[test]
    fn host_names_come_out_of_headers() {
        assert_eq!(hostname_of("127.0.0.1:8765"), "127.0.0.1");
        assert_eq!(hostname_of("LOCALHOST:8765"), "localhost");
        assert_eq!(hostname_of("[::1]:8765"), "::1");
        assert_eq!(hostname_of("user@example.test:8765"), "example.test");
        assert_eq!(origin_hostname("http://127.0.0.1:3000/page"), "127.0.0.1");
        assert_eq!(origin_hostname("https://example.test"), "example.test");
        assert_eq!(origin_hostname("null"), "");
    }

    #[test]
    fn the_registry_has_the_documented_tools() {
        let all = tools();
        assert_eq!(all.len(), 63);
        assert_eq!(all.iter().filter(|tool| tool.read_only).count(), 23);
        // seek is absolute (seconds from the start) and seek_relative moves from the current position.
        let seek = all.iter().find(|tool| tool.name == "seek").expect("seek is listed");
        assert!(!seek.read_only);
        let seek_relative = all.iter().find(|tool| tool.name == "seek_relative").expect("seek_relative is listed");
        assert!(!seek_relative.read_only);
        let raw: Vec<&str> = all.iter().filter(|tool| tool.raw).map(|tool| tool.name).collect();
        assert_eq!(raw, ["call_method"]);
    }

    #[test]
    fn read_only_mode_hides_everything_but_looking() {
        let config = Config {
            enabled: true,
            port: 8765,
            bind_address: "127.0.0.1".to_owned(),
            token: String::new(),
            read_only: true,
            allow_raw_methods: false,
        };
        let enabled: Vec<&str> = tools().iter().filter(|tool| tool_enabled(tool, &config)).map(|tool| tool.name).collect();
        assert_eq!(enabled.len(), 23);
        assert!(enabled.contains(&"get_status"));
        assert!(!enabled.contains(&"set_setting"));
        let mut raw_off = config.clone();
        raw_off.read_only = false;
        let enabled: Vec<&str> = tools().iter().filter(|tool| tool_enabled(tool, &raw_off)).map(|tool| tool.name).collect();
        assert_eq!(enabled.len(), 62);
        assert!(!enabled.contains(&"call_method"));
    }

    #[test]
    fn argument_helpers_reject_the_wrong_shapes() {
        let args = json!({"count": 1.5, "name": "", "flag": "yes", "pick": 3});
        assert_eq!(arg_integer(&args, "count", None, None, None), Err("count must be a whole number".to_owned()));
        assert_eq!(arg_string(&args, "name", true), Err("name must be a non-empty string".to_owned()));
        assert_eq!(arg_bool(&args, "flag", false), Err("flag must be true or false".to_owned()));
        assert_eq!(arg_choice(&args, "pick", &["a", "b"], true), Err("pick must be one of: a, b".to_owned()));
        assert_eq!(arg_integer(&args, "absent", Some(7), None, None), Ok(Some(7)));
    }
}
