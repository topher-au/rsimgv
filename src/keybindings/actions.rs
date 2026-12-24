//! The catalogue of bindable actions. Each action has a name the window runs, a label for the editor, the contexts it
//! can be bound in, and its default keys.
//!
//! An action's name says what it acts on (`cursor.`, `zoom.`, `video.` and so on); the contexts it can be bound in are
//! listed with it, not taken from the name. One action can act in several contexts: `cursor.move` moves the browse
//! cursor, the playlist's selection or the folder tree's, whichever its binding is in. Variants that differ only in a
//! direction, a mode or an amount are one action with a target or a value, such as `cursor.move` with `up` or
//! `video.seek` with `-5`.

use std::cell::RefCell;

/// Where an action applies. A deeper scope takes a chord from a shallower one when both are active.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// Everywhere in the window.
    Global,
    /// Browsing a folder.
    Browse,
    /// Viewing a picture or a video.
    View,
    /// Viewing a picture.
    Image,
    /// Editing a picture in the image viewer's edit mode.
    ImageEditor,
    /// Viewing a video.
    Video,
    /// The playlist has the focus. It applies on top of browsing or the viewer.
    Playlist,
    /// The folder tree has the focus. It applies on top of browsing or the viewer.
    Tree,
}

impl Scope {
    /// The scope's id in the IPC and the keybindings file: `global`, `browse`, `view`, `image`, `video`, `playlist` or `tree`.
    pub fn id(self) -> &'static str {
        match self {
            Scope::Global => "global",
            Scope::Browse => "browse",
            Scope::View => "view",
            Scope::Image => "image",
            Scope::ImageEditor => "image-editor",
            Scope::Video => "video",
            Scope::Playlist => "playlist",
            Scope::Tree => "tree",
        }
    }

    /// Every scope, in the order the editor offers them.
    pub const ALL: [Scope; 8] = [
        Scope::Global,
        Scope::Browse,
        Scope::View,
        Scope::Image,
        Scope::ImageEditor,
        Scope::Video,
        Scope::Playlist,
        Scope::Tree,
    ];

    /// The scope with the id `id`, if there is one.
    pub fn from_id(id: &str) -> Option<Scope> {
        Scope::ALL.into_iter().find(|scope| scope.id() == id)
    }

    pub fn title(self) -> &'static str {
        match self {
            Scope::Global => "Global",
            Scope::Browse => "Browsing",
            Scope::View => "Viewer",
            Scope::Image => "Picture",
            Scope::ImageEditor => "Image Editor",
            Scope::Video => "Video",
            Scope::Playlist => "Playlist",
            Scope::Tree => "Folder Tree",
        }
    }

    /// A short description of when the scope is active.
    pub fn description(self) -> &'static str {
        match self {
            Scope::Global => "Anywhere in the application window",
            Scope::Browse => "When the file browser pane is active",
            Scope::View => "When the media viewer is active",
            Scope::Image => "When the media viewer is showing a picture",
            Scope::ImageEditor => "When a picture is being edited in the viewer",
            Scope::Video => "When the media viewer is playing a video",
            Scope::Playlist => "When the playlist pane is active",
            Scope::Tree => "When the folder tree pane is active",
        }
    }

    /// A small icon for the scope.
    pub fn icon(self) -> &'static str {
        match self {
            Scope::Global => "emblem-system-symbolic",
            Scope::Browse => "folder-symbolic",
            Scope::View => "view-reveal-symbolic",
            Scope::Image => "image-x-generic-symbolic",
            Scope::ImageEditor => "rsimgv-edit-symbolic",
            Scope::Video => "video-x-generic-symbolic",
            Scope::Playlist => "view-list-symbolic",
            Scope::Tree => "folder-open-symbolic",
        }
    }

    /// How specific the scope is: deeper scopes win when both claim a chord.
    pub fn depth(self) -> u8 {
        match self {
            Scope::Global => 0,
            Scope::Browse | Scope::View => 1,
            Scope::Image | Scope::Video => 2,
            Scope::Playlist | Scope::Tree => 3,
            Scope::ImageEditor => 4,
        }
    }

    /// Whether a chord bound in one scope could also be pressed in the other, so binding it in both is a
    /// conflict. Global overlaps everything. Browsing, the playlist, the folder tree and the viewer are never active
    /// together, so they do not overlap one another; the viewer overlaps the picture and video scopes inside it,
    /// and the image editor overlaps both the viewer and the picture it is editing.
    pub fn overlaps(self, other: Scope) -> bool {
        self == other
            || matches!(self, Scope::Global)
            || matches!(other, Scope::Global)
            || matches!(
                (self, other),
                (Scope::View, Scope::Image | Scope::Video | Scope::ImageEditor)
                    | (Scope::Image | Scope::Video | Scope::ImageEditor, Scope::View)
                    | (Scope::Image, Scope::ImageEditor)
                    | (Scope::ImageEditor, Scope::Image)
            )
    }
}

/// The contexts an action can be bound in. Each starts with Global, where a binding works everywhere.
const ANYWHERE: &[Scope] = &Scope::ALL;
const BROWSING: &[Scope] = &[Scope::Global, Scope::Browse];
const VIEWER: &[Scope] = &[Scope::Global, Scope::View, Scope::Image, Scope::Video];
const PICTURE: &[Scope] = &[Scope::Global, Scope::Image];
const PICTURE_OR_EDITOR: &[Scope] = &[Scope::Global, Scope::Image, Scope::ImageEditor];
const IMAGE_EDITOR: &[Scope] = &[Scope::Global, Scope::ImageEditor];
const VIDEO: &[Scope] = &[Scope::Global, Scope::Video];
const PLAYLIST: &[Scope] = &[Scope::Global, Scope::Playlist];
const TREE: &[Scope] = &[Scope::Global, Scope::Tree];
/// The lists with a cursor or a selection: the browse view, the playlist and the folder tree.
const LISTS: &[Scope] = &[Scope::Global, Scope::Browse, Scope::Playlist, Scope::Tree];
/// The lists that can have several items selected at once.
const MULTI_SELECT: &[Scope] = &[Scope::Global, Scope::Browse, Scope::Playlist];
/// What zooms: the browse view's items, and the picture or video in the viewer.
const ZOOMABLE: &[Scope] = &[Scope::Global, Scope::Browse, Scope::View, Scope::Image, Scope::Video];

/// A key an action is bound to by default: the chord, the context it is active in (`None` for the action's own), and
/// the target and value it passes, for an action that takes them (`None` for the action's default).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DefaultKey {
    pub chord: &'static str,
    pub context: Option<Scope>,
    pub target: Option<&'static str>,
    pub value: Option<f64>,
}

/// The default keys of an action: each a chord, then optionally `@ Context`, `=> "target"` and `* value`, such as
/// `"up" @ Playlist => "up"` or `"left" * -5.0`.
macro_rules! keys {
    ($($chord:literal $(@ $context:ident)? $(=> $target:literal)? $(* $value:literal)?),* $(,)?) => {
        &[$(DefaultKey {
            chord: $chord,
            context: keys!(@context $($context)?),
            target: keys!(@some $($target)?),
            value: keys!(@some $($value)?),
        }),*]
    };
    (@context) => { None };
    (@context $context:ident) => { Some(Scope::$context) };
    (@some) => { None };
    (@some $value:literal) => { Some($value) };
}

pub struct ActionInfo {
    /// The name the window runs, with what it acts on as prefix, such as `video.play-pause`.
    pub name: &'static str,
    /// What the action does, in a sentence.
    pub description: &'static str,
    pub label: &'static str,
    /// The symbolic icon the editor shows beside the action.
    pub icon: &'static str,
    /// The contexts the action can be bound in, in the order the editor lists them, Global first.
    pub contexts: &'static [Scope],
    /// The context a binding of the action gets unless it picks another.
    pub home: Scope,
    pub defaults: &'static [DefaultKey],
    /// The choice each binding makes, for an action that takes one.
    pub target: Option<TargetInfo>,
    /// The number each binding passes, for an action that takes one.
    pub value: Option<ValueInfo>,
}

/// An action that runs in any context, with no default keys, target or value: what the builders below start from.
const fn action(name: &'static str, label: &'static str, icon: &'static str, description: &'static str) -> ActionInfo {
    ActionInfo { name, description, label, icon, contexts: ANYWHERE, home: Scope::Global, defaults: &[], target: None, value: None }
}

impl ActionInfo {
    /// The action, bound in `contexts`, with `home` as the context a binding starts in.
    const fn within(self, contexts: &'static [Scope], home: Scope) -> Self {
        Self { contexts, home, ..self }
    }

    const fn keys(self, defaults: &'static [DefaultKey]) -> Self {
        Self { defaults, ..self }
    }

    const fn choosing(self, target: TargetInfo) -> Self {
        Self { target: Some(target), ..self }
    }

    const fn taking(self, value: ValueInfo) -> Self {
        Self { value: Some(value), ..self }
    }
}

/// The action that runs a script. Each binding of it names the script it runs.
pub const SCRIPT_ACTION: &str = "script";

/// The action that shows a notification over the window. Each binding of it carries the message, its level and how
/// long it stays.
pub const NOTIFY_ACTION: &str = "win.notify";

/// The levels a notification can have, as the IPC and the bindings file name them.
pub const NOTIFICATION_LEVELS: [&str; 5] = ["info", "success", "warning", "error", "plain"];

/// How long a notification stays up unless its binding says otherwise, in seconds, and the longest it can be set to.
pub const DEFAULT_NOTIFICATION_SECONDS: f64 = 4.0;
pub const MAX_NOTIFICATION_SECONDS: f64 = 600.0;

impl ActionInfo {
    /// The icon a binding of the action shows, given the target and value it has. Most actions show `icon` whatever
    /// their bindings say; a few show the icon for the direction or amount the binding picks.
    pub fn icon_for(&self, target: Option<&str>, value: Option<f64>) -> &'static str {
        let target = self.target.map(|info| info.name(target));
        let value = value.or(self.value.map(|info| info.default)).unwrap_or(0.0);
        match (self.name, target) {
            ("cursor.move" | "cursor.move-keeping" | "cursor.extend", Some("up")) => "pan-up-symbolic",
            ("cursor.move" | "cursor.move-keeping" | "cursor.extend", Some("down")) => "pan-down-symbolic",
            ("cursor.move" | "cursor.move-keeping" | "cursor.extend", Some("left" | "first")) => "pan-start-symbolic",
            ("cursor.move" | "cursor.move-keeping" | "cursor.extend", Some("right" | "last")) => "pan-end-symbolic",
            ("cursor.move" | "cursor.move-keeping" | "cursor.extend", Some("page-up")) => "arrow-up-double-symbolic",
            ("cursor.move" | "cursor.move-keeping" | "cursor.extend", Some("page-down")) => "arrow-down-double-symbolic",
            ("view.pan", Some("up")) => "pan-up-symbolic",
            ("view.pan", Some("down")) => "pan-down-symbolic",
            ("view.pan", Some("left")) => "pan-start-symbolic",
            ("view.pan", Some("right")) => "pan-end-symbolic",
            ("nav.folder", Some("next" | "next-media")) => "go-jump",
            ("nav.folder", Some("previous" | "previous-media")) => "go-jump-rtl",
            ("playlist.move", Some("up")) => "go-up",
            ("playlist.move", Some("down")) => "go-down",
            ("playlist.move", Some("top")) => "go-top",
            ("playlist.move", Some("bottom")) => "go-bottom",
            ("playlist.step" | "view.step", Some("previous")) => "media-skip-backward",
            ("playlist.step" | "view.step", Some("next")) => "media-skip-forward",
            ("playlist.step" | "view.step", Some("first")) => "go-first-symbolic",
            ("playlist.step" | "view.step", Some("last")) => "go-last-symbolic",
            ("video.seek", _) if value < 0.0 => "media-seek-backward-symbolic",
            ("video.seek", _) => "media-seek-forward-symbolic",
            ("video.chapter", Some("previous")) => "media-skip-backward-symbolic",
            ("video.chapter", Some("next")) => "media-skip-forward-symbolic",
            ("video.frame-seek", _) if value < 0.0 => "media-skip-backward-symbolic",
            ("video.frame-seek", _) => "media-skip-forward-symbolic",
            ("video.volume", _) if value > 0.0 => "audio-volume-high-symbolic",
            ("video.volume", _) if value < 0.0 => "audio-volume-low-symbolic",
            ("video.volume", _) => "audio-volume-medium-symbolic",
            _ => self.icon,
        }
    }

    /// Whether each binding of the action names a script to run.
    pub fn takes_script(&self) -> bool {
        self.name == SCRIPT_ACTION
    }

    /// Whether each binding of the action carries a notification to show.
    pub fn takes_notification(&self) -> bool {
        self.name == NOTIFY_ACTION
    }

    /// The context a binding of the action gets unless it picks another: the action's own.
    pub fn default_context(&self) -> Scope {
        self.home
    }

    /// The contexts the action can be bound in, in the order the editor lists them.
    pub fn contexts(&self) -> &'static [Scope] {
        self.contexts
    }

    /// The group the editor lists the action under, from what its name says it acts on.
    pub fn group(&self) -> &'static str {
        if self.name.starts_with("view.toggle-thumbnail-bar") {
            return "Thumbnail Bar";
        }
        if self.name.starts_with("image.edit-") {
            return "Image Editor";
        }
        match self.name.split_once('.').map_or(self.name, |(group, _)| group) {
            "app" | "cache" => "Application",
            "win" => "Window",
            "nav" => "Navigation",
            "cursor" => "Active Context",
            "browse" | "search" => "File Browser",
            "view" => "Media Viewer",
            "image" => "Image Viewer",
            "video" => "Video Viewer",
            "playlist" => "Playlist",
            "tree" => "Folder Tree",
            "plugin" | SCRIPT_ACTION => "Scripts and Plugins",
            _ => "Other",
        }
    }
}

/// The groups the keybinding editor lists its actions under, in the same order as the contexts they belong to
/// stand in the bindings list (`Scope::ALL`), each with what it holds.
pub const GROUPS: &[(&str, &str)] = &[
    ("Application", "Actions that affect the whole app, regardless of the current window or context."),
    ("Window", "Actions that only affect the currently active window."),
    ("Navigation", "Actions that control the location open in the window or tab."),
    ("Active Context", "Actions that control the cursor of the active frame."),
    ("File Browser", "Actions that are only effective when the File Browser is active."),
    ("Thumbnail Bar", "Actions that are only effective when the Thumbnail Bar is active."),
    ("Media Viewer", "Actions that are only effective when the Media Viewer is open."),
    ("Image Viewer", "Actions that are only effective when an image is being viewed."),
    ("Image Editor", "Actions that are only effective while a picture is being edited."),
    ("Video Viewer", "Actions that are only effective when a video is being viewed."),
    ("Playlist", "Actions that are only effective when the Playlist is active."),
    ("Folder Tree", "Actions that are only effective when the Folder Tree is active."),
    ("Scripts and Plugins", "Actions to run the configured scripts and the actions installed by plugins."),
];

/// The slowest and fastest playback speeds, as multiples of normal.
pub const MIN_SPEED: f64 = 0.05;
pub const MAX_SPEED: f64 = 16.0;

/// What a binding's value counts, which decides how it is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unit {
    /// A change in time, shown as `+ns` or `-ns`.
    Seconds,
    /// A change, shown as `+n%` or `-n%`.
    Percent,
    /// A multiple, shown as `n×`.
    Times,
    /// An angle, shown as `n°`.
    Degrees,
    /// A number of frames, shown as `+n` or `-n`.
    Frames,
}

/// The value a binding passes to an action that takes one: what it is called and counts, the range it is kept
/// within, the step the editor moves it by, how many decimals it shows, and what it is when the binding gives none.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ValueInfo {
    pub label: &'static str,
    pub unit: Unit,
    pub min: f64,
    pub max: f64,
    pub step: f64,
    pub digits: u32,
    pub default: f64,
}

impl ValueInfo {
    /// `value` as it is shown, in its unit, with at most the value's decimals and no trailing zeros.
    pub fn format(&self, value: f64) -> String {
        let mut number = format!("{value:.*}", self.digits as usize);
        if number.contains('.') {
            number = number.trim_end_matches('0').trim_end_matches('.').to_owned();
        }
        // Changes always show their sign.
        let signed = if value >= 0.0 { format!("+{number}") } else { number.clone() };
        match self.unit {
            Unit::Seconds => format!("{signed}s"),
            Unit::Percent => format!("{signed}%"),
            Unit::Times => format!("{number}\u{d7}"),
            Unit::Degrees => format!("{number}\u{b0}"),
            Unit::Frames => signed,
        }
    }
}

/// A choice a binding makes for an action, such as which volume a volume action changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TargetInfo {
    /// What the choice is called in the editor.
    pub label: &'static str,
    /// The target a binding gets when it names none.
    pub default: &'static str,
    /// The targets the action takes, each with the name the bindings file uses and the label the editor shows.
    pub choices: &'static [(&'static str, &'static str)],
}

impl TargetInfo {
    /// The name of `value`, or of the default when it names no target the action takes.
    pub fn name(&self, value: Option<&str>) -> &'static str {
        value
            .and_then(|value| self.choices.iter().find(|(name, _)| *name == value).map(|(name, _)| *name))
            .unwrap_or(self.default)
    }

    /// What `value` is called, or the default when it names no target the action takes.
    pub fn title(&self, value: Option<&str>) -> &'static str {
        let name = self.name(value);
        self.choices.iter().find(|(choice, _)| *choice == name).map_or(self.default, |(_, title)| *title)
    }

    /// Whether `value` names a target the action takes.
    pub fn has(&self, value: &str) -> bool {
        self.choices.iter().any(|(name, _)| *name == value)
    }
}

/// The volume a volume action adjusts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum VolumeTarget {
    /// The video shown, or the next one.
    #[default]
    Video,
    /// The application's own volume, which videos without one of their own start at.
    Application,
}

impl VolumeTarget {
    /// The name of the target in a bindings file.
    pub const fn name(self) -> &'static str {
        match self {
            VolumeTarget::Video => "video",
            VolumeTarget::Application => "application",
        }
    }

    /// The target `name` calls for, if it is one.
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "video" => Some(VolumeTarget::Video),
            "application" => Some(VolumeTarget::Application),
            _ => None,
        }
    }
}

/// The targets a binding of a volume action can choose between.
/// The chapters `video.chapter` can go to.
pub const CHAPTER_STEPS: &[(&str, &str)] = &[("previous", "Previous"), ("next", "Next")];
pub const VOLUME_TARGETS: &[(&str, &str)] = &[(VolumeTarget::Video.name(), "Current Video"), (VolumeTarget::Application.name(), "Application")];

/// The aspect ratios a binding of the set-aspect action can choose between, and that the cycle action steps through.
pub const ASPECT_TARGETS: &[(&str, &str)] =
    &[("auto", "Original"), ("4:3", "4:3"), ("16:9", "16:9"), ("9:16", "9:16"), ("1:1", "1:1"), ("3:2", "3:2"), ("2:3", "2:3"), ("21:9", "21:9")];

/// Where `cursor.move` and its kin move to.
pub const CURSOR_DIRECTIONS: &[(&str, &str)] = &[
    ("up", "Up"),
    ("down", "Down"),
    ("left", "Left"),
    ("right", "Right"),
    ("page-up", "Page Up"),
    ("page-down", "Page Down"),
    ("first", "First"),
    ("last", "Last"),
];

/// The ways `view.pan` moves the picture or video.
pub const PAN_DIRECTIONS: &[(&str, &str)] = &[("up", "Up"), ("down", "Down"), ("left", "Left"), ("right", "Right")];

/// Where an action that steps through items goes.
pub const STEPS: &[(&str, &str)] = &[("next", "Next"), ("previous", "Previous"), ("first", "First"), ("last", "Last")];

/// Which way a cycle goes: on to the next choice, back to the previous one, or back to the first.
pub const CYCLE_DIRECTIONS: &[(&str, &str)] = &[("forward", "Forward"), ("backward", "Backward"), ("reset", "Reset")];

/// The two ways a step can go, for actions with no first or last.
pub const NEXT_PREVIOUS: &[(&str, &str)] = &[("next", "Next"), ("previous", "Previous")];

/// The directions an image being edited can be turned.
pub const EDIT_ROTATE_DIRECTIONS: &[(&str, &str)] = &[("clockwise", "Clockwise"), ("counterclockwise", "Counter-clockwise")];

/// The ways an image being edited can be mirrored.
pub const EDIT_FLIP_DIRECTIONS: &[(&str, &str)] = &[("horizontal", "Left-Right"), ("vertical", "Top-Bottom")];

/// The fit modes of `image.fit`.
pub const FIT_MODES: &[(&str, &str)] =
    &[("window", "Fit Window"), ("width", "Fit Width"), ("height", "Fit Height"), ("fill", "Fill Window"), ("original", "Original Size")];

/// Where `zoom.in` and `zoom.out` keep in place.
pub const ZOOM_ANCHORS: &[(&str, &str)] = &[("center", "Center"), ("pointer", "Pointer")];

const fn targets(label: &'static str, default: &'static str, choices: &'static [(&'static str, &'static str)]) -> TargetInfo {
    TargetInfo { label, default, choices }
}

/// The target the action `name` takes from its bindings, if it takes one.
pub fn target_info(name: &str) -> Option<TargetInfo> {
    find(name).and_then(|action| action.target)
}

/// The value the action `name` takes from its bindings, if it takes one.
pub fn value_info(name: &str) -> Option<ValueInfo> {
    find(name).and_then(|action| action.value)
}

/// Where the Settings action can open the preferences: a section, or a tab in one, each named by the path
/// to it -- `section`, `section/tab` -- and shown behind that path. From preferences.ui sections and tab pages.
const SETTINGS_PLACES: &[(&str, &str)] = &[
    ("default", "Default"),
    ("general", "General"),
    ("general/General", "General › General"),
    ("general/Per-File Settings", "General › Per-File Settings"),
    ("general/View History", "General › View History"),
    ("browsing", "Browsing"),
    ("browsing/Items", "Browsing › Items"),
    ("browsing/Folders", "Browsing › Folders"),
    ("browsing/Playlist", "Browsing › Playlist"),
    ("viewer", "Viewer"),
    ("viewer/Display", "Viewer › Display"),
    ("viewer/Thumbnails", "Viewer › Thumbnails"),
    ("viewer/Overlay", "Viewer › Overlay"),
    ("images", "Images"),
    ("images/Fit and zoom", "Images › Fit and zoom"),
    ("images/Display", "Images › Display"),
    ("videos", "Videos"),
    ("videos/Playback", "Videos › Playback"),
    ("videos/Framing", "Videos › Framing"),
    ("videos/SVP", "Videos › SVP"),
    ("keybindings", "Keybindings"),
    ("keybindings/Keyboard", "Keybindings › Keyboard"),
    ("keybindings/Mouse", "Keybindings › Mouse"),
    ("integration", "Integration"),
    ("integration/Scripts", "Integration › Scripts"),
    ("integration/Remote control", "Integration › Remote control"),
    ("plugins", "Plugins"),
    ("plugins/Plugins", "Plugins › Plugins"),
    ("plugins/Advanced", "Plugins › Advanced"),
    ("performance", "Performance"),
    ("performance/Performance", "Performance › Performance"),
    ("about", "About"),
    ("about/About", "About › About"),
];

/// The preferences the Open Settings to Option action can open the settings at, each named by the path to it --
/// `section/tab/group/item`, with an empty group where the row sits in none -- and shown behind that path. From
/// preferences.ui titled rows.
const SETTINGS_PREFERENCES: &[(&str, &str)] = &[
    ("general/General/Startup/Start location", "General › General › Start location"),
    ("general/General/Startup/Start directory", "General › General › Start directory"),
    ("general/General/Animations/Animate the sidebars and thumbnail bar", "General › General › Animate the sidebars and thumbnail bar"),
    ("general/General/Animations/Animation time", "General › General › Animation time"),
    ("general/Per-File Settings/File settings/Remember settings for each file", "General › Per-File Settings › Remember settings for each file"),
    ("general/Per-File Settings/Playback/Playback position", "General › Per-File Settings › Playback position"),
    ("general/Per-File Settings/Playback/Playback speed", "General › Per-File Settings › Playback speed"),
    ("general/Per-File Settings/Playback/Volume", "General › Per-File Settings › Volume"),
    ("general/Per-File Settings/Playback/Aspect ratio", "General › Per-File Settings › Aspect ratio"),
    ("general/Per-File Settings/View/Rotation and mirroring", "General › Per-File Settings › Rotation and mirroring"),
    ("general/Per-File Settings/View/Zoom level", "General › Per-File Settings › Zoom level"),
    ("general/Per-File Settings/View/Zoom position", "General › Per-File Settings › Zoom position"),
    ("general/View History//Track viewing history", "General › View History › Track viewing history"),
    ("general/View History//Show views and watch time", "General › View History › Show views and watch time"),
    ("general/View History/Pictures/Count pictures", "General › View History › Count pictures"),
    ("general/View History/Pictures/Picture view time", "General › View History › Picture view time"),
    ("general/View History/Videos/Count videos", "General › View History › Count videos"),
    ("general/View History/Videos/Video watch time", "General › View History › Video watch time"),
    ("general/View History/Videos/Video watch percentage", "General › View History › Video watch percentage"),
    ("general/View History/Videos/Count paused videos", "General › View History › Count paused videos"),
    ("general/View History/Heatmap/Track the heatmap", "General › View History › Track the heatmap"),
    ("general/View History/Heatmap/Share of a part to watch", "General › View History › Share of a part to watch"),
    ("general/View History/Heatmap/Heat per play", "General › View History › Heat per play"),
    ("browsing/Items/Layout/Item size", "Browsing › Items › Item size"),
    ("browsing/Items/Layout/Show filename", "Browsing › Items › Show filename"),
    ("browsing/Items/Thumbnails/Crop thumbnails to a square", "Browsing › Items › Crop thumbnails to a square"),
    ("browsing/Items/Thumbnails/Show remote titles", "Browsing › Items › Show remote titles"),
    ("browsing/Items/Thumbnails/Crop video thumbnails to the locked crop", "Browsing › Items › Crop video thumbnails to the locked crop"),
    ("browsing/Items/Thumbnails/Video previews", "Browsing › Items › Video previews"),
    ("browsing/Items/Badges/❤️ Favourites", "Browsing › Items › ❤️ Favourites"),
    ("browsing/Items/Badges/⭐ Rating", "Browsing › Items › ⭐ Rating"),
    ("browsing/Items/Badges/📜 Playlist", "Browsing › Items › 📜 Playlist"),
    ("browsing/Items/Badges/👁 Views", "Browsing › Items › 👁 Views"),
    ("browsing/Items/Badges/Badges sharing a corner", "Browsing › Items › Badges sharing a corner"),
    ("browsing/Items/Badges/Background behind badges", "Browsing › Items › Background behind badges"),
    ("browsing/Items/Badges/Badge size", "Browsing › Items › Badge size"),
    ("browsing/Items/Badges/Badge margin", "Browsing › Items › Badge margin"),
    ("browsing/Folders/Contents/Show folders", "Browsing › Folders › Show folders"),
    ("browsing/Folders/Contents/Show hidden files and folders", "Browsing › Folders › Show hidden files and folders"),
    ("browsing/Folders/Contents/Show pictures", "Browsing › Folders › Show pictures"),
    ("browsing/Folders/Contents/Show videos", "Browsing › Folders › Show videos"),
    ("browsing/Folders/Contents/Only show compatible media files", "Browsing › Folders › Only show compatible media files"),
    ("browsing/Folders/Contents/Only show favourites", "Browsing › Folders › Only show favourites"),
    ("browsing/Folders/Sorting/Default sorting", "Browsing › Folders › Default sorting"),
    ("browsing/Folders/Sorting/Default sort order", "Browsing › Folders › Default sort order"),
    ("browsing/Folders/Sorting/Remember folder sort settings", "Browsing › Folders › Remember folder sort settings"),
    ("browsing/Folders/Folder tree/Collapse other folders when navigating", "Browsing › Folders › Collapse other folders when navigating"),
    ("browsing/Folders/Folder tree/Follow changes on disk", "Browsing › Folders › Follow changes on disk"),
    ("browsing/Folders/Folder previews/Show folder previews", "Browsing › Folders › Show folder previews"),
    ("browsing/Folders/Folder previews/Number of previews", "Browsing › Folders › Number of previews"),
    ("browsing/Folders/Folder previews/Fit previews to pictures", "Browsing › Folders › Fit previews to pictures"),
    ("browsing/Folders/Folder previews/Cycle folder previews", "Browsing › Folders › Cycle folder previews"),
    ("browsing/Playlist//Repeat the playlist", "Browsing › Playlist › Repeat the playlist"),
    ("browsing/Playlist//Read playlist lengths in the background", "Browsing › Playlist › Read playlist lengths in the background"),
    ("browsing/Playlist//Playlist window header", "Browsing › Playlist › Playlist window header"),
    ("browsing/Playlist/Columns/Position column", "Browsing › Playlist › Position column"),
    ("browsing/Playlist/Columns/Name column", "Browsing › Playlist › Name column"),
    ("browsing/Playlist/Columns/Length column", "Browsing › Playlist › Length column"),
    ("browsing/Playlist/Columns/Filename column", "Browsing › Playlist › Filename column"),
    ("viewer/Display/Window/Open in fullscreen", "Viewer › Display › Open in fullscreen"),
    ("viewer/Display/Window/Hide the cursor when idle", "Viewer › Display › Hide the cursor when idle"),
    ("viewer/Display/Window/Image info in window title", "Viewer › Display › Image info in window title"),
    ("viewer/Display/Window/Status bar", "Viewer › Display › Status bar"),
    ("viewer/Display/Navigation/When reaching the end", "Viewer › Display › When reaching the end"),
    ("viewer/Display/Navigation/Slideshow delay", "Viewer › Display › Slideshow delay"),
    ("viewer/Display/Navigation/Shuffle slideshow", "Viewer › Display › Shuffle slideshow"),
    ("viewer/Display/Navigation/Screenshot folder", "Viewer › Display › Screenshot folder"),
    ("viewer/Display/Navigation/Screenshot file name", "Viewer › Display › Screenshot file name"),
    ("viewer/Thumbnails/Thumbnail Bar/Show thumbnail bar", "Viewer › Thumbnails › Show thumbnail bar"),
    ("viewer/Thumbnails/Thumbnail Bar/Position", "Viewer › Thumbnails › Position"),
    ("viewer/Thumbnails/Thumbnail Bar/Float over the picture", "Viewer › Thumbnails › Float over the picture"),
    ("viewer/Thumbnails/Thumbnail Bar/Keep a floating bar shown", "Viewer › Thumbnails › Keep a floating bar shown"),
    ("viewer/Thumbnails/Thumbnail Bar/Thumbnail size", "Viewer › Thumbnails › Thumbnail size"),
    ("viewer/Thumbnails/Thumbnail Bar/Show filenames", "Viewer › Thumbnails › Show filenames"),
    ("images/Fit and zoom/Fit/Default fit", "Images › Fit and zoom › Default fit"),
    ("images/Fit and zoom/Fit/Maintain fit mode when switching images", "Images › Fit and zoom › Maintain fit mode when switching images"),
    ("images/Fit and zoom/Fit/One-to-one focus", "Images › Fit and zoom › One-to-one focus"),
    ("images/Fit and zoom/Fit/Expand images up to", "Images › Fit and zoom › Expand images up to"),
    ("images/Fit and zoom/Zoom/Unlock minimum zoom", "Images › Fit and zoom › Unlock minimum zoom"),
    ("images/Fit and zoom/Zoom/Zoom step", "Images › Fit and zoom › Zoom step"),
    ("images/Fit and zoom/Zoom/Zoom indicator", "Images › Fit and zoom › Zoom indicator"),
    ("images/Fit and zoom/Zoom/Animate zoom and pan", "Images › Fit and zoom › Animate zoom and pan"),
    ("images/Display/Scaling/Scaling quality", "Images › Display › Scaling quality"),
    ("images/Display/Scaling/Smooth upscaling", "Images › Display › Smooth upscaling"),
    ("images/Display/Background/Blurred background behind images", "Images › Display › Blurred background behind images"),
    ("videos/Playback/Player/Player backend", "Videos › Playback › Player backend"),
    ("videos/Playback/Player/Start delay", "Videos › Playback › Start delay"),
    ("videos/Playback/Player/Scale times by playback speed", "Videos › Playback › Scale times by playback speed"),
    ("videos/Playback/MPV/Render with OpenGL", "Videos › Playback › Render with OpenGL"),
    ("videos/Playback/MPV/mpv options", "Videos › Playback › mpv options"),
    ("videos/Playback/Video controls/Lock the controls", "Videos › Playback › Lock the controls"),
    ("videos/Playback/Video controls/Reset the controls", "Videos › Playback › Reset the controls"),
    ("videos/Framing/Cropping/Crop black bars and backdrops", "Videos › Framing › Crop black bars and backdrops"),
    ("videos/Framing/Cropping/Find the picture by", "Videos › Framing › Find the picture by"),
    ("videos/Framing/Cropping/Crop shape", "Videos › Framing › Crop shape"),
    ("videos/Framing/Cropping/Trim from the edges", "Videos › Framing › Trim from the edges"),
    ("videos/Framing/Backdrop/Blurred backdrop", "Videos › Framing › Blurred backdrop"),
    ("videos/Framing/Backdrop/Backdrop zoom", "Videos › Framing › Backdrop zoom"),
    ("videos/Framing/Backdrop/Backdrop blur", "Videos › Framing › Backdrop blur"),
    ("videos/Framing/Backdrop/Backdrop brightness", "Videos › Framing › Backdrop brightness"),
    ("videos/SVP/SVP frame interpolation/Interpolate frames with SVP", "Videos › SVP › Interpolate frames with SVP"),
    ("videos/SVP/SVP frame interpolation/NVIDIA optical flow", "Videos › SVP › NVIDIA optical flow"),
    ("videos/SVP/SVP frame interpolation/Plugin libraries", "Videos › SVP › Plugin libraries"),
    ("videos/SVP/Frame rate/Output frame rate", "Videos › SVP › Output frame rate"),
    ("videos/SVP/Frame rate/Target frame rate", "Videos › SVP › Target frame rate"),
    ("videos/SVP/Frame rate/Minimum frame rate", "Videos › SVP › Minimum frame rate"),
    ("videos/SVP/Frame rate/Maximum frame rate", "Videos › SVP › Maximum frame rate"),
    ("videos/SVP/Seeking/Pause SVP while seeking", "Videos › SVP › Pause SVP while seeking"),
    ("videos/SVP/Seeking/Seconds until SVP comes back", "Videos › SVP › Seconds until SVP comes back"),
    ("keybindings/Mouse/Left button/Single click", "Keybindings › Mouse › Single click"),
    ("keybindings/Mouse/Left button/Double click", "Keybindings › Mouse › Double click"),
    ("keybindings/Mouse/Right button/Single click", "Keybindings › Mouse › Single click"),
    ("keybindings/Mouse/Right button/Double click", "Keybindings › Mouse › Double click"),
    ("keybindings/Mouse/Middle button/Single click", "Keybindings › Mouse › Single click"),
    ("keybindings/Mouse/Middle button/Double click", "Keybindings › Mouse › Double click"),
    ("keybindings/Mouse/Back button (button 4)/Single click", "Keybindings › Mouse › Single click"),
    ("keybindings/Mouse/Back button (button 4)/Double click", "Keybindings › Mouse › Double click"),
    ("keybindings/Mouse/Forward button (button 5)/Single click", "Keybindings › Mouse › Single click"),
    ("keybindings/Mouse/Forward button (button 5)/Double click", "Keybindings › Mouse › Double click"),
    ("keybindings/Mouse/Window/Drag the window by the media frame", "Keybindings › Mouse › Drag the window by the media frame"),
    ("keybindings/Mouse/Window/Hold to drag", "Keybindings › Mouse › Hold to drag"),
    ("keybindings/Mouse/Scroll wheel/Scroll on video", "Keybindings › Mouse › Scroll on video"),
    ("keybindings/Mouse/Scroll wheel/Scroll on images", "Keybindings › Mouse › Scroll on images"),
    ("keybindings/Mouse/Scroll wheel/Hold to zoom", "Keybindings › Mouse › Hold to zoom"),
    ("keybindings/Mouse/Scroll wheel/Zoom at the cursor", "Keybindings › Mouse › Zoom at the cursor"),
    ("keybindings/Mouse/Scroll wheel/Scroll speed", "Keybindings › Mouse › Scroll speed"),
    ("integration/Remote control//Unix socket", "Integration › Remote control › Unix socket"),
    ("integration/Remote control//Socket path, blank for the default", "Integration › Remote control › Socket path, blank for the default"),
    ("integration/Remote control//TCP socket", "Integration › Remote control › TCP socket"),
    ("integration/Remote control//TCP port", "Integration › Remote control › TCP port"),
    ("integration/Remote control//HTTP", "Integration › Remote control › HTTP"),
    ("integration/Remote control//HTTP port", "Integration › Remote control › HTTP port"),
    ("integration/Remote control//Allow other machines to control rsimgv", "Integration › Remote control › Allow other machines to control rsimgv"),
    ("plugins/Advanced/Reloading/Allow reloading plugins", "Plugins › Advanced › Allow reloading plugins"),
    ("plugins/Advanced/Reloading/Auto-reload Python plugins", "Plugins › Advanced › Auto-reload Python plugins"),
    ("plugins/Advanced/Reloading/Allow reloading plugins individually", "Plugins › Advanced › Allow reloading plugins individually"),
    ("performance/Performance/Thumbnail generator/Aggressiveness", "Performance › Performance › Aggressiveness"),
    ("performance/Performance/Thumbnail generator/Thread count", "Performance › Performance › Thread count"),
    ("performance/Performance/Thumbnail generator/Enable thumbnail cache", "Performance › Performance › Enable thumbnail cache"),
    ("performance/Performance/Thumbnail generator/Unload offscreen thumbnails", "Performance › Performance › Unload offscreen thumbnails"),
    ("performance/Performance/Thumbnail generator/Largest picture thumbnail", "Performance › Performance › Largest picture thumbnail"),
    ("performance/Performance/Thumbnail generator/Largest video thumbnail", "Performance › Performance › Largest video thumbnail"),
    ("performance/Performance/Caches/Thumbnails", "Performance › Performance › Thumbnails"),
    ("performance/Performance/Caches/Video frames", "Performance › Performance › Video frames"),
    ("performance/Performance/Caches/Video durations", "Performance › Performance › Video durations"),
    ("performance/Performance/Caches/File copies", "Performance › Performance › File copies"),
    ("performance/Performance/Caches/All caches", "Performance › Performance › All caches"),
    ("performance/Performance/Images/Enable image preloading", "Performance › Performance › Enable image preloading"),
    ("about/About//Version", "About › About › Version"),
    ("about/About//Developer", "About › About › Developer"),
    ("about/About//Copyright", "About › About › Copyright"),
    ("about/About//License", "About › About › License"),
];
/// Every built-in bindable action, in the order the editor lists them.
pub const ACTIONS: &[ActionInfo] = &[
    // The application and the window.
    action("app.quit", "Quit", "application-exit-symbolic", "Close the application.").keys(keys!["ctrl+q"]),
    action(
        "win.settings",
        "Open Settings",
        "preferences-system-symbolic",
        "Open the settings window on the page or tab the binding chooses.",
    )
    .choosing(targets("Where", "default", SETTINGS_PLACES))
    .keys(keys!["ctrl+comma", "ctrl+shift+comma" => "keybindings"]),
    action(
        "win.settings-option",
        "Open Settings to Option",
        "preferences-system-symbolic",
        "Open the settings window at the preference the binding chooses, highlighting it.",
    )
    .choosing(targets("Preference", "general/General/Startup/Start location", SETTINGS_PREFERENCES)),
    action("win.toggle-fullscreen", "Fullscreen", "view-fullscreen-symbolic", "Switch the window between fullscreen and windowed.")
        .keys(keys!["f11"]),
    action(
        "win.present",
        "Bring Window Forward",
        "window-restore-symbolic",
        "Show the window and take focus, bringing it in front of the other windows. Stash and the Stash plugin use it when a file is handed over, so it opens where the user is taken.",
    ),
    action("win.toggle-sidebar", "Toggle Sidebar", "sidebar-show-symbolic", "Show or hide the sidebar.").keys(keys!["f9"]),
    action("win.toggle-bookmarks", "Toggle Bookmarks", "user-bookmarks-symbolic", "Expand or collapse the bookmarks list in the sidebar."),
    action("win.toggle-filesystem", "Toggle Filesystem", "drive-harddisk-symbolic", "Expand or collapse the folder tree in the sidebar."),
    action(
        "win.toggle-playlist",
        "Toggle Playlist Panel",
        "view-list-symbolic",
        "Show the playlist beside the browse view, on the side opposite the sidebar, or hide it. While it is in its own window, that window comes forward.",
    )
    .keys(keys!["ctrl+shift+p"]),
    action("win.playlist-detach", "Detach Playlist", "window-new-symbolic", "Take the playlist out into a window of its own, or put it back beside the browse view."),
    action(
        "win.toggle-viewer",
        "Toggle Viewer",
        "view-reveal-symbolic",
        "Show the selected picture or video in the viewer, or return to the browse view, without changing the item shown or selected.",
    )
    .keys(keys!["b"]),
    action(
        "win.focus",
        "Move Focus",
        "media-playlist-repeat-symbolic",
        "Move the keyboard focus: to the next or previous of the folder tree, the browse view or viewer, and the playlist, skipping any that is hidden, or to the one the binding names, showing it if it is hidden.",
    )
    .choosing(targets(
        "Where",
        "next",
        &[("next", "Next Pane"), ("previous", "Previous Pane"), ("tree", "Folder Tree"), ("content", "Browser / Viewer"), ("playlist", "Playlist")],
    ))
    .keys(keys!["f6", "shift+f6" => "previous"]),
    action(
        "win.toggle-keybinds",
        "Toggle Keybinds Overlay",
        "input-keyboard-symbolic",
        "Show or hide a list of the keybindings in force where you are: the ones for browsing, or for the viewer, a picture or a video, and the global ones.",
    )
    .keys(keys!["f1"]),
    action(NOTIFY_ACTION, "Show Notification", "dialog-information-symbolic", "Show a message over the window. Each binding sets the message, its level and how many seconds it stays."),
    action(
        SCRIPT_ACTION,
        "Run Script",
        "utilities-terminal-symbolic",
        "Run one of the scripts from the Scripts page on the item under the cursor while browsing, or on the item the viewer shows. Each binding picks its script.",
    ),
    // Moving between folders.
    action("nav.back", "Back", "go-previous-symbolic", "Go back to the folder shown before this one.").keys(keys!["alt+left"]),
    action("nav.forward", "Forward", "go-next-symbolic", "Go forward to the folder after this one in the history.").keys(keys!["alt+right"]),
    action("nav.up", "Go Up", "go-up-symbolic", "Go to the parent folder.").keys(keys!["alt+up", "q" @ Browse, "backspace" @ Browse]),
    action(
        "nav.folder",
        "Jump Folder",
        "go-jump",
        "Go to the next or previous folder in depth-first order of the folder tree; in the viewer, to the next or previous folder with a picture or video, showing its first. The with-media steps always skip folders without pictures or videos.",
    )
    .choosing(targets(
        "Folder",
        "next",
        &[("next", "Next"), ("previous", "Previous"), ("next-media", "Next with Media"), ("previous-media", "Previous with Media")],
    )),
    action("nav.open-folder", "Open Folder", "folder-open-symbolic", "Choose a folder to browse in this window.").keys(keys!["ctrl+o"]),
    action("nav.edit-location", "Edit Location", "document-edit-symbolic", "Type a path to open, in the path bar.").keys(keys!["ctrl+l"]),
    action("nav.bookmark", "Bookmark Folder", "bookmark-new-symbolic", "Bookmark the folder shown, under a name you choose.").keys(keys!["ctrl+d"]),
    // The browse view, the playlist and the folder tree: whichever the binding is in.
    action(
        "cursor.move",
        "Move Cursor",
        "transform-move-symbolic",
        "Move the cursor in the browse view, or the selection in the playlist or the folder tree, marking only where it lands.",
    )
    .within(LISTS, Scope::Browse)
    .choosing(targets("Direction", "down", CURSOR_DIRECTIONS))
    .keys(keys![
        "up" => "up", "w" => "up", "down", "s", "left" => "left", "a" => "left", "right" => "right", "d" => "right",
        "page_up" => "page-up", "page_down" => "page-down", "home" => "first", "end" => "last",
        "up" @ Playlist => "up", "down" @ Playlist, "page_up" @ Playlist => "page-up", "page_down" @ Playlist => "page-down",
        "home" @ Playlist => "first", "end" @ Playlist => "last",
        "up" @ Tree => "up", "down" @ Tree, "page_up" @ Tree => "page-up", "page_down" @ Tree => "page-down",
        "home" @ Tree => "first", "end" @ Tree => "last",
    ]),
    action("cursor.move-keeping", "Move Cursor Keeping Selection", "go-down-symbolic", "Move the browse cursor, keeping the marked items as they are.")
        .within(BROWSING, Scope::Browse)
        .choosing(targets("Direction", "down", CURSOR_DIRECTIONS))
        .keys(keys![
            "ctrl+up" => "up", "ctrl+down", "ctrl+left" => "left", "ctrl+right" => "right",
            "ctrl+page_up" => "page-up", "ctrl+page_down" => "page-down", "ctrl+home" => "first", "ctrl+end" => "last",
        ]),
    action(
        "cursor.extend",
        "Extend Selection",
        "go-down-symbolic",
        "Move the browse cursor, marking every item from the anchor to it, or add the rows up to where it goes to the playlist's selection.",
    )
    .within(MULTI_SELECT, Scope::Browse)
    .choosing(targets("Direction", "down", CURSOR_DIRECTIONS))
    .keys(keys![
        "shift+up" => "up", "shift+down", "shift+left" => "left", "shift+right" => "right",
        "shift+page_up" => "page-up", "shift+page_down" => "page-down", "shift+home" => "first", "shift+end" => "last",
        "shift+up" @ Playlist => "up", "shift+down" @ Playlist, "shift+page_up" @ Playlist => "page-up",
        "shift+page_down" @ Playlist => "page-down", "shift+home" @ Playlist => "first", "shift+end" @ Playlist => "last",
    ]),
    action("cursor.toggle-mark", "Toggle Selection", "emblem-default-symbolic", "Mark the item under the cursor, or unmark it if it is marked, leaving the other marks as they are.")
        .within(BROWSING, Scope::Browse)
        .keys(keys!["ctrl+space"]),
    action("cursor.select-all", "Select All", "edit-select-all-symbolic", "Mark every item in the folder, or select every row of the playlist that the search shows.")
        .within(MULTI_SELECT, Scope::Browse)
        .keys(keys!["ctrl+a", "ctrl+a" @ Playlist]),
    action(
        "cursor.activate",
        "Open",
        "document-open-symbolic",
        "Open the item under the cursor: a folder is browsed, a picture or video is shown in the viewer. In the playlist, play the selected item; in the folder tree, expand the selected folder or collapse it. A video otherwise starts where it was left; the From Beginning choice starts it from the beginning instead.",
    )
    .within(LISTS, Scope::Browse)
    .choosing(targets("Start", "saved-position", &[("saved-position", "Saved position"), ("from-start", "From beginning")]))
    .keys(keys!["e", "return", "return" @ Playlist, "return" @ Tree]),
    // Browsing.
    action(
        "browse.properties",
        "Properties",
        "document-properties-symbolic",
        "Show the properties of the marked items, or of the item under the cursor, or of the folder if there is none: what they are, how big, when they changed, and their permissions.",
    )
    .within(BROWSING, Scope::Browse)
    .keys(keys!["alt+return"]),
    action("browse.show-tooltip", "Show Tooltip", "dialog-information-symbolic", "Show the description of the item under the cursor, which otherwise opens only when the pointer rests over an item.")
        .within(BROWSING, Scope::Browse),
    // These change what the viewer lists as well, so they can be bound anywhere.
    action("browse.toggle-hidden", "Toggle Hidden Files", "view-reveal-symbolic", "Show or hide hidden files and folders.")
        .within(ANYWHERE, Scope::Browse)
        .keys(keys!["ctrl+h"]),
    action("browse.toggle-media-only", "Toggle Media Only", "video-x-generic-symbolic", "Show only pictures and videos, or every file.")
        .within(ANYWHERE, Scope::Browse)
        .keys(keys!["ctrl+m"]),
    action("browse.toggle-favourites-only", "Toggle Favourites Only", "emblem-favorite-symbolic", "Show only favourited items in the browse view, or every item.")
        .within(ANYWHERE, Scope::Browse),
    action("browse.toggle-filename", "Toggle Filename", "insert-text-symbolic", "Show or hide each item's filename.").within(BROWSING, Scope::Browse),
    action("browse.toggle-item-info", "Toggle Item Info", "dialog-information-symbolic", "Show or hide each item's information under its name.")
        .within(BROWSING, Scope::Browse),
    action(
        "browse.toggle-remote-titles",
        "Toggle Remote Titles",
        "text-x-generic-symbolic",
        "Show the title another system, such as Stash, knows a file by in place of its file name in the browse view, the playlist and the thumbnail bar, or show file names instead.",
    )
    .within(ANYWHERE, Scope::Browse),
    // Searching the browse view or the playlist.
    action(
        "search.toggle",
        "Toggle Search",
        "system-search-symbolic",
        "Show the search bar of the browse view, to filter the items by name or an attribute and include subfolders, or the playlist's search field; or hide it and show every item again.",
    )
    .within(MULTI_SELECT, Scope::Browse)
    .keys(keys!["ctrl+shift+f", "ctrl+f" @ Playlist]),
    action("search.focus", "Focus Search", "edit-find-symbolic", "Show the search of the browse view or the playlist if it is hidden, and move the focus to it.")
        .within(MULTI_SELECT, Scope::Browse)
        .keys(keys!["ctrl+f"]),
    // Zooming the browse view's items, the picture or the video.
    action(
        "zoom.in",
        "Zoom In",
        "zoom-in-symbolic",
        "Enlarge the picture or the video, or the items of the browse view. A picture can keep the point under the pointer in place instead of its middle.",
    )
    .within(ZOOMABLE, Scope::View)
    .choosing(targets("Keep in place", "center", ZOOM_ANCHORS))
    .keys(keys![
        "ctrl+shift+equal" @ Browse, "ctrl+equal" @ Browse, "shift+equal" @ Image, "equal" @ Image, "shift+equal" @ Video, "equal" @ Video,
    ]),
    action(
        "zoom.out",
        "Zoom Out",
        "zoom-out-symbolic",
        "Shrink the picture or the video, or the items of the browse view. A picture can keep the point under the pointer in place instead of its middle.",
    )
    .within(ZOOMABLE, Scope::View)
    .choosing(targets("Keep in place", "center", ZOOM_ANCHORS))
    .keys(keys!["ctrl+minus" @ Browse, "minus" @ Image, "minus" @ Video]),
    action(
        "zoom.reset",
        "Reset Zoom",
        "zoom-fit-best-symbolic",
        "Show all of the video again, fit the picture as it was before it was zoomed, or put the browse view's items back to their default size.",
    )
    .within(ZOOMABLE, Scope::View)
    .keys(keys!["ctrl+0" @ Browse, "0" @ Image, "0" @ Video]),
    // The viewer, for a picture or a video.
    action("view.step", "Next or Previous Item", "go-next-symbolic", "Show the picture or video after or before this one, or the first or last, in the folder, or in the playlist while the viewer shows that.")
        .within(VIEWER, Scope::View)
        .choosing(targets("Item", "next", STEPS))
        .keys(keys!["period", "comma" => "previous", "shift+comma" => "first", "shift+period" => "last"]),
    action("view.close", "Close Viewer", "window-close-symbolic", "Close the viewer and return to the browse view.")
        .within(VIEWER, Scope::View)
        .keys(keys!["q", "escape"]),
    action("view.pin", "Pin Viewer Header", "view-pin-symbolic", "Keep the viewer's header above the picture in fullscreen, and a video's controls shown.")
        .within(VIEWER, Scope::View)
        .keys(keys!["p"]),
    action("view.toggle-thumbnail-bar", "Toggle Thumbnail Bar", "view-grid-symbolic", "Show or hide the viewer's thumbnail bar.")
        .within(VIEWER, Scope::View)
        .keys(keys!["t"]),
    action("view.toggle-thumbnail-bar-pin", "Pin Thumbnail Bar", "view-pin-symbolic", "Keep the floating thumbnail bar shown, or let it hide until the pointer comes near.")
        .within(VIEWER, Scope::View),
    action("view.toggle-thumbnail-bar-overlay", "Toggle Thumbnail Bar Overlay", "window-restore-symbolic", "Float the thumbnail bar over the picture, or put it beside the picture.")
        .within(VIEWER, Scope::View),
    action("view.toggle-status-bar", "Toggle Status Bar", "view-continuous-symbolic", "Show or hide the status bar under the viewer's item.").within(VIEWER, Scope::View),
    action(
        "view.toggle-slideshow",
        "Toggle Slideshow",
        "media-skip-forward-symbolic",
        "Run a slideshow, or stop it: show the next item in the folder or the playlist when a video ends or a picture has been up for the slideshow delay.",
    )
    .within(VIEWER, Scope::View)
    .keys(keys!["n"]),
    action(
        "view.toggle-slideshow-shuffle",
        "Toggle Slideshow Shuffle",
        "media-playlist-shuffle-symbolic",
        "Have the slideshow show the items in a random order, each once before any comes round again, or in order again.",
    )
    .within(VIEWER, Scope::View)
    .keys(keys!["shift+n"]),
    action(
        "view.save-screenshot",
        "Save Screenshot",
        "camera-photo-symbolic",
        "Save the picture, or the video's current frame, as a PNG in the screenshot folder, named by the screenshot file name template.",
    )
    .within(VIEWER, Scope::View),
    action(
        "view.copy-screenshot",
        "Copy Screenshot",
        "edit-copy-symbolic",
        "Copy the picture, or the video's current frame, to the clipboard as an image.",
    )
    .within(VIEWER, Scope::View),
    action(
        "view.open-screenshot",
        "Open Screenshot in New Tab",
        "window-new-symbolic",
        "Save the picture, or the video's current frame, as a PNG in the screenshot folder, named by the screenshot file name template, and open it in a new tab.",
    )
    .within(VIEWER, Scope::View),
    action("view.rotate", "Rotate", "object-rotate-right-symbolic", "Turn the picture or video by the angle bound: clockwise, or counter-clockwise with a negative angle.")
        .within(VIEWER, Scope::View)
        .taking(ValueInfo { label: "Degrees", unit: Unit::Degrees, min: -270.0, max: 270.0, step: 90.0, digits: 0, default: 90.0 }),
    action("view.set-rotation", "Set Rotation", "object-rotate-right-symbolic", "Turn the picture or video to the angle bound, clockwise from how the file has it: 0, 90, 180 or 270 degrees.")
        .within(VIEWER, Scope::View)
        .taking(ValueInfo { label: "Degrees", unit: Unit::Degrees, min: 0.0, max: 270.0, step: 90.0, digits: 0, default: 0.0 }),
    action("view.flip", "Flip", "object-flip-horizontal-symbolic", "Mirror the picture or video from left to right, or from top to bottom.")
        .within(VIEWER, Scope::View)
        .choosing(targets("Mirror", "horizontal", &[("horizontal", "Left-Right"), ("vertical", "Top-Bottom")])),
    action("view.pan", "Pan", "transform-move-symbolic", "Move the picture, or the zoomed part of the video, within the window.")
        .within(VIEWER, Scope::View)
        .choosing(targets("Direction", "up", PAN_DIRECTIONS))
        .keys(keys![
            "up" @ Image, "down" @ Image => "down", "left" @ Image => "left", "right" @ Image => "right",
            "ctrl+shift+up" @ Video, "ctrl+shift+down" @ Video => "down", "ctrl+shift+left" @ Video => "left", "ctrl+shift+right" @ Video => "right",
        ]),
    // Pictures.
    action("image.fit", "Change Fit Mode", "zoom-fit-best-symbolic", "Scale the picture to the window, its width or its height, to cover it, cropping what overhangs, or show it at its own size.")
        .within(PICTURE, Scope::Image)
        .choosing(targets("Mode", "window", FIT_MODES))
        .keys(keys!["1", "2" => "width", "3" => "height", "4" => "original", "5" => "fill"]),
    action("image.fit-cycle", "Cycle Fit Mode", "zoom-fit-best-symbolic", "Switch to the next fit mode: window, width, height, fill, then original size.")
        .within(PICTURE, Scope::Image)
        .keys(keys!["f"]),
    action("image.toggle-upscaled", "Toggle Upscaled", "image-x-generic-symbolic", "Switch between the picture and its upscaled copy.")
        .within(PICTURE, Scope::Image)
        .keys(keys!["u"]),
    action("image.compare-upscaled", "Compare Upscaled", "view-dual-symbolic", "Show the upscaled picture beside its original, with a divider to drag between them.")
        .within(PICTURE, Scope::Image)
        .keys(keys!["shift+u"]),
    action("image.edit", "Edit Picture", "rsimgv-edit-symbolic", "Enter edit mode for the picture shown, hiding the sidebars and background blur, or leave it discarding changes.")
        .within(PICTURE_OR_EDITOR, Scope::Image),
    action("image.edit-rotate", "Rotate Edited Picture", "object-rotate-right-symbolic", "Turn the picture being edited by a quarter turn, clockwise or counter-clockwise.")
        .within(IMAGE_EDITOR, Scope::ImageEditor)
        .choosing(targets("Direction", "clockwise", EDIT_ROTATE_DIRECTIONS)),
    action("image.edit-flip", "Flip Edited Picture", "object-flip-horizontal-symbolic", "Mirror the picture being edited from left to right, or from top to bottom.")
        .within(IMAGE_EDITOR, Scope::ImageEditor)
        .choosing(targets("Mirror", "horizontal", EDIT_FLIP_DIRECTIONS)),
    action("image.edit-crop", "Crop Picture", "rsimgv-crop-symbolic", "Select the part of the picture being edited to keep, or stop selecting.")
        .within(IMAGE_EDITOR, Scope::ImageEditor),
    action("image.edit-resize", "Resize Picture", "rsimgv-resize-symbolic", "Change the size of the picture being edited.")
        .within(IMAGE_EDITOR, Scope::ImageEditor),
    action("image.edit-undo", "Undo Edit", "edit-undo-symbolic", "Undo the last change made in this editing session.")
        .within(IMAGE_EDITOR, Scope::ImageEditor)
        .keys(keys!["ctrl+z"]),
    action("image.edit-redo", "Redo Edit", "edit-redo-symbolic", "Redo the last change undone in this editing session.")
        .within(IMAGE_EDITOR, Scope::ImageEditor)
        .keys(keys!["ctrl+shift+z"]),
    action("image.edit-save", "Save Edited Picture", "document-save-symbolic", "Write the changes to the picture being edited over its file and leave edit mode. Active only after a change is made.")
        .within(IMAGE_EDITOR, Scope::ImageEditor)
        .keys(keys!["ctrl+s"]),
    action("image.edit-save-as", "Save Edited Picture As", "document-save-as-symbolic", "Ask where to save the picture being edited, write it there and leave edit mode. Active only after a change is made.")
        .within(IMAGE_EDITOR, Scope::ImageEditor)
        .keys(keys!["ctrl+shift+s"]),
    action("image.edit-cancel", "Cancel Editing", "edit-clear-symbolic", "Leave edit mode, asking whether to save unsaved changes first.")
        .within(IMAGE_EDITOR, Scope::ImageEditor),
    // Videos.
    action("video.play-pause", "Play / Pause", "media-playback-start-symbolic", "Play the video, or pause it while it plays.")
        .within(VIDEO, Scope::Video)
        .keys(keys!["space"]),
    action("video.seek", "Seek", "media-seek-forward-symbolic", "Move the playback position by the number of seconds bound; a negative number goes back.")
        .within(VIDEO, Scope::Video)
        .taking(ValueInfo { label: "Seconds", unit: Unit::Seconds, min: -3600.0, max: 3600.0, step: 1.0, digits: 1, default: 10.0 })
        .keys(keys!["right" * 5.0, "left" * -5.0]),
    action("video.frame-seek", "Seek by Frames", "media-skip-forward-symbolic", "Step by the number of frames bound, forwards or back with a negative number.")
        .within(VIDEO, Scope::Video)
        .taking(ValueInfo { label: "Frames", unit: Unit::Frames, min: -1000.0, max: 1000.0, step: 1.0, digits: 0, default: 1.0 }),
    action("video.chapter", "Seek by Chapter", "media-skip-forward-symbolic", "Go to the start of the next or previous chapter of the video. Nothing happens when the video has no chapter to go to.")
        .within(VIDEO, Scope::Video)
        .choosing(targets("Chapter", "next", CHAPTER_STEPS)),
    action("video.set-speed", "Set Speed", "power-profile-performance-symbolic", "Play at the speed bound, such as 2 for double speed or 0.5 for half; 1 is normal.")
        .within(VIDEO, Scope::Video)
        .taking(ValueInfo { label: "Speed", unit: Unit::Times, min: MIN_SPEED, max: MAX_SPEED, step: 0.25, digits: 2, default: 1.0 }),
    action("video.adjust-speed", "Adjust Speed", "power-profile-balanced-symbolic", "Change the playback speed by the percentage bound; a negative amount slows it.")
        .within(VIDEO, Scope::Video)
        .taking(ValueInfo { label: "Change", unit: Unit::Percent, min: -MAX_SPEED * 100.0, max: MAX_SPEED * 100.0, step: 5.0, digits: 0, default: 25.0 }),
    action(
        "video.volume",
        "Adjust Volume",
        "audio-volume-high-symbolic",
        "Change the volume of the video shown, or of the application, by the percentage bound; a negative number turns it down.",
    )
    .within(VIDEO, Scope::Video)
    .choosing(targets("Volume", VolumeTarget::Video.name(), VOLUME_TARGETS))
    .taking(ValueInfo { label: "Change", unit: Unit::Percent, min: -100.0, max: 100.0, step: 1.0, digits: 0, default: 5.0 })
    .keys(keys!["up" * 5.0, "down" * -5.0]),
    action("video.mute", "Mute", "audio-volume-muted-symbolic", "Mute the sound, or unmute it.").within(VIDEO, Scope::Video).keys(keys!["m"]),
    action("video.repeat", "Toggle Repeat", "media-playlist-repeat-symbolic", "Play the video again from the start when it ends, or stop repeating it.")
        .within(VIDEO, Scope::Video)
        .keys(keys!["r"]),
    action("video.toggle-svp", "Toggle SVP", "video-display-symbolic", "Turn SVP frame interpolation on or off.").within(VIDEO, Scope::Video).keys(keys!["v"]),
    action("video.toggle-backdrop", "Toggle Backdrop", "view-reveal-symbolic", "Fill the space round the video with a blurred, zoomed copy of it, or stop doing so.")
        .within(VIDEO, Scope::Video),
    action("video.toggle-crop", "Toggle Crop Detection", "edit-crop-symbolic", "Crop the video to its picture, or stop detecting where to crop it.").within(VIDEO, Scope::Video),
    action("video.cycle-crop-ratio", "Cycle Crop Shape", "object-select-symbolic", "Cycle the shape the video is cropped to through auto and the standard aspect ratios.")
        .within(VIDEO, Scope::Video)
        .choosing(targets("Direction", "forward", CYCLE_DIRECTIONS)),
    action("video.edit-crop", "Edit Crop", "edit-crop-symbolic", "Drag the crop over the video, then apply it or cancel.").within(VIDEO, Scope::Video),
    action("video.lock-crop", "Lock Crop", "changes-prevent-symbolic", "Hold the crop the video has now so it stops being detected, or let it be found again.")
        .within(VIDEO, Scope::Video),
    action(
        "video.set-aspect",
        "Set Aspect Ratio",
        "video-display-symbolic",
        "Set the output aspect ratio of the video to the ratio the binding chooses, or back to the video's own with Original.",
    )
    .within(VIDEO, Scope::Video)
    .choosing(targets("Aspect ratio", "auto", ASPECT_TARGETS)),
    action("video.cycle-aspect", "Cycle Aspect Ratio", "object-select-symbolic", "Cycle the output aspect ratio of the video through Original and the common aspect ratios.")
        .within(VIDEO, Scope::Video)
        .choosing(targets("Direction", "forward", CYCLE_DIRECTIONS)),
    action(
        "video.timeline-set",
        "Apply Settings From Here",
        "document-edit-symbolic",
        "From the position on, apply the video's turn, mirror, zoom, crop and speed as they are now, in place of any set for about here.",
    )
    .within(VIDEO, Scope::Video)
    .keys(keys!["k"]),
    action("video.timeline-remove", "Remove Settings Here", "edit-delete-symbolic", "Take away the settings that apply at the position, so the ones before them hold again.")
        .within(VIDEO, Scope::Video)
        .keys(keys!["shift+k"]),
    action("video.timeline-clear", "Clear Timed Settings", "edit-clear-all-symbolic", "Take away every setting set to apply from a time on in the video.")
        .within(VIDEO, Scope::Video)
        .keys(keys!["ctrl+shift+k"]),
    action("video.timeline-step", "Step Timed Settings", "media-skip-forward-symbolic", "Skip to the next or previous time settings apply from.")
        .within(VIDEO, Scope::Video)
        .choosing(targets("Direction", "next", NEXT_PREVIOUS))
        .keys(keys!["l", "j" => "previous"]),
    action("video.set-thumbnail-frame", "Set Current Frame as Thumbnail", "filmgrain", "Make the frame the video shows now the one its thumbnail is made from.")
        .within(VIDEO, Scope::Video),
    action(
        "item.toggle-favourite",
        "Toggle Favourite",
        "emblem-favorite-symbolic",
        "Make the item the viewer shows, or the item under the cursor while browsing, a favourite, or take it back. Favourites have a red heart on their item in the browse view.",
    )
    .keys(keys!["h"]),
    action(
        "item.edit-tags",
        "Edit Tags",
        "tag-symbolic",
        "Change the tags of the item the viewer shows, or of the item under the cursor while browsing, where its filesystem has tags to change, such as a Stash scene.",
    ),
    action(
        "item.edit-performers",
        "Edit Performers",
        "system-users-symbolic",
        "Change the performers of the item the viewer shows, or of the item under the cursor while browsing, where its filesystem has performers to change, such as a Stash scene.",
    ),
    action(
        "item.edit-properties",
        "Edit Properties",
        "document-properties-symbolic",
        "Change the properties of the item the viewer shows, or of the item under the cursor while browsing, where its filesystem has properties to change, such as a Stash scene's or image's title, code, details, date and URLs.",
    ),
    action("item.rate", "Rate Item", "starred-symbolic", "Give the item the viewer shows a rating of one to five stars, or take its rating away. It is kept with the item's viewing history, and shared with plugins such as Stash.")
        .within(VIEWER, Scope::View)
        .choosing(targets(
            "Rating",
            "clear",
            &[("clear", "No rating"), ("1", "1 star"), ("2", "2 stars"), ("3", "3 stars"), ("4", "4 stars"), ("5", "5 stars")],
        )),
    // The playlist, from anywhere.
    action(
        "playlist.toggle",
        "Add to or Remove from Playlist",
        "list-add-symbolic",
        "Add the item the viewer shows to the playlist, or the item under the cursor or the marked items while browsing, or remove them if they are already in it. A folder stands for the pictures and videos in and under it.",
    )
    .keys(keys!["i"]),
    action("playlist.play", "Play Playlist", "media-playlist-play", "Show the playlist in the viewer, from the item it was left on. The folder being browsed stays as it is.")
        .keys(keys!["ctrl+p"]),
    action(
        "playlist.step",
        "Next or Previous Playlist Item",
        "media-skip-forward-symbolic",
        "Show the next or previous item in the playlist, going round at the ends, or the first or last. If the viewer is not showing the playlist, next and previous show it from the item it was left on.",
    )
    .choosing(targets("Item", "next", STEPS))
    .keys(keys!["bracketright", "bracketleft" => "previous"]),
    action("playlist.load", "Load Playlist", "document-open-symbolic", "Choose an M3U, PLS or XSPF file to load into the playlist."),
    action("playlist.save", "Save Playlist", "document-save-as-symbolic", "Save the playlist as an M3U, PLS or XSPF file."),
    action("playlist.clear", "Clear Playlist", "edit-clear-all-symbolic", "Remove everything from the playlist, after asking."),
    action(
        "playlist.shuffle",
        "Shuffle Playlist",
        "media-playlist-shuffle-symbolic",
        "Shuffle the order the playlist plays in, or go back to the order its items were made in. The other order is kept either way.",
    ),
    // The caches, cleared after asking. Each makes the thing again when it is next wanted.
    action(
        "cache.clear-thumbnails",
        "Clear Thumbnail Cache",
        "edit-clear-all-symbolic",
        "Delete the thumbnails kept on disk and let go of the ones in memory, after asking. They are made again when next shown. Pictures and videos are not touched.",
    ),
    action(
        "cache.clear-frames",
        "Clear Video Frame Cache",
        "edit-clear-all-symbolic",
        "Delete the video frames kept on disk and let go of the ones in memory, after asking. They are made again when next wanted. Pictures and videos are not touched.",
    ),
    action(
        "cache.clear-durations",
        "Clear Duration Cache",
        "edit-clear-all-symbolic",
        "Delete how long each video was found to be, after asking. It is worked out again when its frames are next wanted. Pictures and videos are not touched.",
    ),
    action(
        "cache.clear-copies",
        "Clear File Copy Cache",
        "edit-clear-all-symbolic",
        "Delete the local copies of files that have no path of their own, after asking. They are copied again when next needed. Pictures and videos are not touched.",
    ),
    action(
        "cache.clear-all",
        "Clear All Caches",
        "edit-clear-all-symbolic",
        "Delete every cache kept on disk and let go of the thumbnails and frames in memory, after asking. Everything is made or copied again when next wanted. Pictures and videos are not touched.",
    ),
    // The playlist, while it has the focus.
    action("playlist.move", "Move Playlist Items", "go-up-symbolic", "Move the selected playlist items up or down one place, or to the start or end of the playlist, together and keeping their order.")
        .within(PLAYLIST, Scope::Playlist)
        .choosing(targets("Where", "up", &[("up", "Up"), ("down", "Down"), ("top", "To Start"), ("bottom", "To End")]))
        .keys(keys!["ctrl+up", "ctrl+down" => "down", "ctrl+home" => "top", "ctrl+end" => "bottom"]),
    action("playlist.remove-selected", "Remove Selected Items", "list-remove-symbolic", "Remove the selected items from the playlist.")
        .within(PLAYLIST, Scope::Playlist)
        .keys(keys!["delete"]),
    // The folder tree, while it has the focus.
    action("tree.expand", "Expand Folder", "pan-end-symbolic", "Expand the selected folder in the folder tree.").within(TREE, Scope::Tree).keys(keys!["right"]),
    action("tree.collapse", "Collapse Folder", "pan-down-symbolic", "Collapse the selected folder in the folder tree.").within(TREE, Scope::Tree).keys(keys!["left"]),
];

/// An action from an earlier catalogue, and what it is now: an action, with the target and value that stand for it
/// when it is now one choice of an action that takes one. Bindings files and remote calls that still use the old name
/// are read through this.
pub struct Renamed {
    pub old: &'static str,
    pub new: &'static str,
    pub target: Option<&'static str>,
    pub value: Option<f64>,
}

const fn renamed(old: &'static str, new: &'static str) -> Renamed {
    Renamed { old, new, target: None, value: None }
}

impl Renamed {
    const fn to(self, target: &'static str) -> Self {
        Self { target: Some(target), ..self }
    }

    const fn by(self, value: f64) -> Self {
        Self { value: Some(value), ..self }
    }

    /// The context the old action's bindings were in unless they said another: the one its group gave it.
    pub fn old_context(&self) -> Scope {
        match self.old.split_once('.').map(|(group, _)| group) {
            Some("browse") => Scope::Browse,
            Some("view") => Scope::View,
            Some("image") => Scope::Image,
            Some("video") => Scope::Video,
            Some("playlist") => Scope::Playlist,
            Some("tree") => Scope::Tree,
            _ => Scope::Global,
        }
    }
}

/// Every action of the first bindings file schema that is now called something else, or is one choice of another.
/// Where several old actions became one, each is the part of it bound in its old context with its target and value.
pub const RENAMED: &[Renamed] = &[
    renamed("win.settings-keybindings", "win.settings").to("keybindings"),
    renamed("win.navigate-back", "nav.back"),
    renamed("win.navigate-forward", "nav.forward"),
    renamed("win.navigate-up", "nav.up"),
    renamed("browse.up-directory", "nav.up"),
    renamed("win.next-folder", "nav.folder").to("next"),
    renamed("win.previous-folder", "nav.folder").to("previous"),
    renamed("win.next-media-folder", "nav.folder").to("next-media"),
    renamed("win.previous-media-folder", "nav.folder").to("previous-media"),
    renamed("win.open-folder", "nav.open-folder"),
    renamed("win.edit-location", "nav.edit-location"),
    renamed("win.bookmark-folder", "nav.bookmark"),
    renamed("win.focus-cycle", "win.focus").to("next"),
    renamed("win.focus-cycle-reverse", "win.focus").to("previous"),
    renamed("win.focus-tree", "win.focus").to("tree"),
    renamed("win.focus-playlist", "win.focus").to("playlist"),
    renamed("win.focus-viewer", "win.focus").to("content"),
    renamed("win.playlist-toggle", "playlist.toggle"),
    renamed("win.playlist-play", "playlist.play"),
    renamed("win.playlist-next", "playlist.step").to("next"),
    renamed("win.playlist-previous", "playlist.step").to("previous"),
    renamed("win.playlist-first", "playlist.step").to("first"),
    renamed("win.playlist-last", "playlist.step").to("last"),
    renamed("win.playlist-load", "playlist.load"),
    renamed("win.playlist-save", "playlist.save"),
    renamed("win.playlist-clear", "playlist.clear"),
    renamed("win.playlist-shuffle", "playlist.shuffle"),
    renamed("browse.cursor-up", "cursor.move").to("up"),
    renamed("browse.cursor-down", "cursor.move").to("down"),
    renamed("browse.cursor-previous", "cursor.move").to("left"),
    renamed("browse.cursor-next", "cursor.move").to("right"),
    renamed("browse.cursor-page-up", "cursor.move").to("page-up"),
    renamed("browse.cursor-page-down", "cursor.move").to("page-down"),
    renamed("browse.first", "cursor.move").to("first"),
    renamed("browse.last", "cursor.move").to("last"),
    renamed("browse.keep-up", "cursor.move-keeping").to("up"),
    renamed("browse.keep-down", "cursor.move-keeping").to("down"),
    renamed("browse.keep-previous", "cursor.move-keeping").to("left"),
    renamed("browse.keep-next", "cursor.move-keeping").to("right"),
    renamed("browse.keep-page-up", "cursor.move-keeping").to("page-up"),
    renamed("browse.keep-page-down", "cursor.move-keeping").to("page-down"),
    renamed("browse.extend-up", "cursor.extend").to("up"),
    renamed("browse.extend-down", "cursor.extend").to("down"),
    renamed("browse.extend-previous", "cursor.extend").to("left"),
    renamed("browse.extend-next", "cursor.extend").to("right"),
    renamed("browse.extend-page-up", "cursor.extend").to("page-up"),
    renamed("browse.extend-page-down", "cursor.extend").to("page-down"),
    renamed("browse.toggle-mark", "cursor.toggle-mark"),
    renamed("browse.select-all", "cursor.select-all"),
    renamed("browse.open", "cursor.activate"),
    renamed("browse.toggle-search", "search.toggle"),
    renamed("browse.thumbnail-larger", "zoom.in").to("center"),
    renamed("browse.thumbnail-smaller", "zoom.out").to("center"),
    renamed("playlist.cursor-up", "cursor.move").to("up"),
    renamed("playlist.cursor-down", "cursor.move").to("down"),
    renamed("playlist.extend-up", "cursor.extend").to("up"),
    renamed("playlist.extend-down", "cursor.extend").to("down"),
    renamed("playlist.select-all", "cursor.select-all"),
    renamed("playlist.move-up", "playlist.move").to("up"),
    renamed("playlist.move-down", "playlist.move").to("down"),
    renamed("playlist.move-top", "playlist.move").to("top"),
    renamed("playlist.move-bottom", "playlist.move").to("bottom"),
    renamed("playlist.toggle-search", "search.toggle"),
    renamed("playlist.focus-search", "search.focus"),
    renamed("tree.cursor-up", "cursor.move").to("up"),
    renamed("tree.cursor-down", "cursor.move").to("down"),
    renamed("tree.first", "cursor.move").to("first"),
    renamed("tree.last", "cursor.move").to("last"),
    renamed("tree.activate", "cursor.activate"),
    renamed("view.next", "view.step").to("next"),
    renamed("view.previous", "view.step").to("previous"),
    renamed("view.first", "view.step").to("first"),
    renamed("view.last", "view.step").to("last"),
    renamed("view.rotate-clockwise", "view.rotate").by(90.0),
    renamed("view.rotate-counter-clockwise", "view.rotate").by(-90.0),
    renamed("view.flip-horizontal", "view.flip").to("horizontal"),
    renamed("view.flip-vertical", "view.flip").to("vertical"),
    renamed("image.zoom-in", "zoom.in").to("center"),
    renamed("image.zoom-out", "zoom.out").to("center"),
    renamed("image.zoom-in-at-pointer", "zoom.in").to("pointer"),
    renamed("image.zoom-out-at-pointer", "zoom.out").to("pointer"),
    renamed("image.fit-window", "image.fit").to("window"),
    renamed("image.fit-width", "image.fit").to("width"),
    renamed("image.fit-height", "image.fit").to("height"),
    renamed("image.fit-fill", "image.fit").to("fill"),
    renamed("image.fit-original", "image.fit").to("original"),
    renamed("image.pan-up", "view.pan").to("up"),
    renamed("image.pan-down", "view.pan").to("down"),
    renamed("image.pan-left", "view.pan").to("left"),
    renamed("image.pan-right", "view.pan").to("right"),
    renamed("video.seek-forward", "video.seek").by(5.0),
    renamed("video.seek-backward", "video.seek").by(-5.0),
    renamed("video.volume-up", "video.volume").by(5.0),
    renamed("video.volume-down", "video.volume").by(-5.0),
    renamed("video.zoom-in", "zoom.in").to("center"),
    renamed("video.zoom-out", "zoom.out").to("center"),
    renamed("video.zoom-reset", "zoom.reset"),
    renamed("video.pan-up", "view.pan").to("up"),
    renamed("video.pan-down", "view.pan").to("down"),
    renamed("video.pan-left", "view.pan").to("left"),
    renamed("video.pan-right", "view.pan").to("right"),
    renamed("video.timeline-next", "video.timeline-step").to("next"),
    renamed("video.timeline-previous", "video.timeline-step").to("previous"),
];

/// What the action of an earlier catalogue called `old` is now, if it has been renamed.
pub fn renamed_from(old: &str) -> Option<&'static Renamed> {
    RENAMED.iter().find(|renamed| renamed.old == old)
}

/// The built-in actions plus the actions plugins contributed this session. The registry starts with the
/// built-ins; plugins register before the binding table is first used, so their defaults are part of it.
pub fn all() -> Vec<&'static ActionInfo> {
    REGISTRY.with(|registry| registry.borrow().clone())
}

/// The catalogue entry for `name`, if there is one.
pub fn find(name: &str) -> Option<&'static ActionInfo> {
    REGISTRY.with(|registry| registry.borrow().iter().copied().find(|action| action.name == name))
}

/// A token identifying one plugin-contributed catalogue entry, returned when it is registered so a reload
/// can unregister exactly that entry (the leaked strings stay leaked; names are static per entry).
pub type PluginActionToken = u64;

/// Adds an action contributed by a plugin and returns its entry token (see `PluginActionToken`). The strings
/// are leaked for the process lifetime: actions are few, and every part of the keybinding and menu code treats
/// catalogue entries as `'static`. A plugin action is bound in its own scope or globally, or anywhere if its
/// scope is Global. Default keys are stored in canonical chord form.
pub fn register_plugin_action(
    name: &str,
    label: &str,
    description: &str,
    scope: Scope,
    icon: &str,
    defaults: &[String],
) -> PluginActionToken {
    fn leak(text: &str) -> &'static str {
        Box::leak(text.to_owned().into_boxed_str())
    }

    let default_keys: &'static [DefaultKey] = Box::leak(
        defaults
            .iter()
            .map(|chord| {
                let chord = super::chord::canonical(chord).unwrap_or_else(|| chord.to_owned());
                DefaultKey { chord: leak(&chord), context: None, target: None, value: None }
            })
            .collect::<Vec<_>>()
            .into_boxed_slice(),
    );
    let contexts = match scope {
        Scope::Global => ANYWHERE,
        Scope::Browse => BROWSING,
        Scope::View => VIEWER,
        Scope::Image => PICTURE,
        Scope::ImageEditor => IMAGE_EDITOR,
        Scope::Video => VIDEO,
        Scope::Playlist => PLAYLIST,
        Scope::Tree => TREE,
    };
    let action: &'static ActionInfo = Box::leak(Box::new(ActionInfo {
        name: leak(name),
        description: leak(description),
        label: leak(label),
        icon: leak(icon),
        contexts,
        home: scope,
        defaults: default_keys,
        target: None,
        value: None,
    }));
    REGISTRY.with(|registry| registry.borrow_mut().push(action));
    action as *const ActionInfo as PluginActionToken
}

/// Removes the plugin catalogue entry `token` names, if it is still registered. Built-in entries cannot be
/// removed this way: their tokens are never handed out.
pub fn unregister_plugin_action(token: PluginActionToken) {
    REGISTRY.with(|registry| {
        registry.borrow_mut().retain(|action| *action as *const ActionInfo as PluginActionToken != token);
    });
}

thread_local! {
    static REGISTRY: RefCell<Vec<&'static ActionInfo>> = RefCell::new(ACTIONS.iter().collect());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn contexts(name: &str) -> Vec<Scope> {
        find(name).unwrap_or_else(|| panic!("no action {name}")).contexts().to_vec()
    }

    #[test]
    fn viewer_actions_can_be_bound_for_pictures_and_videos_alone() {
        for name in ["view.step", "view.close", "view.pin", "view.pan", "view.rotate"] {
            assert_eq!(contexts(name), [Scope::Global, Scope::View, Scope::Image, Scope::Video], "{name}");
            assert_eq!(find(name).unwrap().default_context(), Scope::View, "{name} starts in the viewer");
        }
    }

    #[test]
    fn window_actions_can_be_bound_anywhere() {
        for name in ["win.toggle-fullscreen", "nav.folder", "playlist.step", "playlist.toggle", "item.toggle-favourite", "app.quit", "script", "browse.toggle-hidden", "win.focus"] {
            assert_eq!(contexts(name), Scope::ALL, "{name}");
        }
        assert_eq!(find("script").unwrap().default_context(), Scope::Global);
        assert_eq!(find("browse.toggle-hidden").unwrap().default_context(), Scope::Browse, "it still starts in browsing");
    }

    #[test]
    fn actions_that_need_what_they_act_on_stay_where_it_is() {
        assert_eq!(contexts("browse.properties"), [Scope::Global, Scope::Browse]);
        assert_eq!(contexts("image.fit"), [Scope::Global, Scope::Image]);
        assert_eq!(contexts("video.mute"), [Scope::Global, Scope::Video]);
        assert_eq!(contexts("playlist.move"), [Scope::Global, Scope::Playlist]);
        assert_eq!(contexts("tree.expand"), [Scope::Global, Scope::Tree]);
    }

    #[test]
    fn one_action_acts_in_each_list_it_can_be_bound_in() {
        assert_eq!(contexts("cursor.move"), [Scope::Global, Scope::Browse, Scope::Playlist, Scope::Tree]);
        assert_eq!(contexts("cursor.extend"), [Scope::Global, Scope::Browse, Scope::Playlist]);
        assert_eq!(contexts("search.toggle"), [Scope::Global, Scope::Browse, Scope::Playlist]);
        assert_eq!(contexts("zoom.in"), [Scope::Global, Scope::Browse, Scope::View, Scope::Image, Scope::Video]);
    }

    #[test]
    fn the_volume_action_chooses_the_video_or_the_application() {
        let info = target_info("video.volume").expect("the volume action takes a target");
        assert_eq!(info.default, "video");
        assert!(info.has("application") && info.has("video") && !info.has("elsewhere"));
        assert_eq!(info.title(Some("application")), "Application");
        assert_eq!(info.title(None), "Current Video");
        assert!(target_info("video.mute").is_none());

        let aspect = target_info("video.set-aspect").expect("the aspect action takes a ratio");
        assert_eq!(aspect.default, "auto");
        assert!(aspect.has("16:9") && aspect.has("21:9") && !aspect.has("elsewhere"));
        assert_eq!(aspect.title(Some("16:9")), "16:9");
    }

    #[test]
    fn cursor_activate_chooses_saved_position_or_the_beginning() {
        let info = target_info("cursor.activate").expect("opening takes a start choice");
        assert_eq!(info.default, "saved-position");
        assert!(info.has("saved-position") && info.has("from-start") && !info.has("elsewhere"));
        assert_eq!(info.name(None), "saved-position");
        assert_eq!(info.name(Some("bogus")), "saved-position");
        assert_eq!(info.title(Some("from-start")), "From beginning");
    }

    #[test]
    fn every_action_starts_in_a_context_it_can_be_bound_in() {
        for action in ACTIONS {
            assert!(action.contexts().contains(&action.default_context()), "{}", action.name);
            assert_eq!(action.contexts().first(), Some(&Scope::Global), "{} can always be global", action.name);
        }
    }

    #[test]
    fn every_default_key_fits_its_action() {
        for action in ACTIONS {
            for key in action.defaults {
                let context = key.context.unwrap_or(action.home);
                assert!(action.contexts().contains(&context), "{} {} in {context:?}", action.name, key.chord);
                if let Some(target) = key.target {
                    assert!(action.target.is_some_and(|info| info.has(target)), "{} {} => {target}", action.name, key.chord);
                }
                assert!(key.value.is_none() || action.value.is_some(), "{} {} takes no value", action.name, key.chord);
                assert!(super::super::chord::canonical(key.chord).is_some(), "{} {}", action.name, key.chord);
            }
        }
    }

    #[test]
    fn every_renamed_action_names_a_choice_of_an_action() {
        for renamed in RENAMED {
            let action = find(renamed.new).unwrap_or_else(|| panic!("{} became {}, which is missing", renamed.old, renamed.new));
            assert!(find(renamed.old).is_none(), "{} is still an action", renamed.old);
            if let Some(target) = renamed.target {
                assert!(action.target.is_some_and(|info| info.has(target)), "{} => {target}", renamed.new);
            }
            assert!(renamed.value.is_none() || action.value.is_some(), "{} takes no value", renamed.new);
            assert!(action.contexts().contains(&renamed.old_context()), "{} cannot be bound where {} was", renamed.new, renamed.old);
        }
    }

    #[test]
    fn action_names_are_unique() {
        for (index, action) in ACTIONS.iter().enumerate() {
            assert!(ACTIONS[index + 1..].iter().all(|other| other.name != action.name), "{} twice", action.name);
        }
    }
}
