use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;

use adw::subclass::prelude::*;
use gio::prelude::StaticType;
use gtk::prelude::*;
use gtk::{gdk, gio, glib};

use crate::settings::Settings;
use crate::settings::{ChangedHandler, GuardHandle};
use crate::keybindings::actions::{
    find as find_action, renamed_from, ActionInfo, Scope, VolumeTarget, ACTIONS, DEFAULT_NOTIFICATION_SECONDS, MAX_NOTIFICATION_SECONDS, NOTIFY_ACTION,
    SCRIPT_ACTION,
};
use super::browse_view::{sort_direction_labels, InfoField, ListedFile};
use crate::storage::bookmarks::{self, Bookmark};
use crate::storage::favourites::Favourites;
use crate::playlist::{self, format::{self, Format}};
use super::image_canvas::{Fit, OriginalFocus, Scaling, PAN_STEP};
use super::media_viewer::{side_from_name, FolderEnd, ZoomIndicator};
use super::key_handler::ActionKeyHandler;
use super::menus;
use super::fs_tree::TreeSnapshot;
use super::path_bar::OpenTarget;
use super::{BrowseSearch, BrowseView, FsTree, HeaderBar, MediaViewer, MessageOverlay, NavigationBar, OverlaySplitView, PathBar, PreferencesDialog, ShownItem};
use super::{CursorMove, Level, Message};
use super::message_overlay::MessageId;
use super::keybinds_overlay::KeybindsOverlay;
use super::playlist_panel::{stamp, PlaylistPanel, SortColumn};
use super::thumbnail_bar::LabelDisplay;
use crate::media::zoom::ZOOM_STEP;
use crate::media::orientation::Orientation;
use crate::fs::caches::{self, Cache};
use crate::fs::metadata::MediaInfo;
use crate::vfs::{self, Location};

/// Where the viewer last played from, which the toggle viewer action returns to.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum PlaybackSource {
    /// The item selected in the browse view.
    #[default]
    Selection,
    /// The playlist.
    Playlist,
}

mod imp {
    use super::*;

    #[derive(Default, gtk::CompositeTemplate)]
    #[template(resource = "/au/topher/rsimgv/ui/window.ui")]
    pub struct Window {
        #[template_child]
        pub tree: TemplateChild<FsTree>,
        #[template_child]
        pub split: TemplateChild<OverlaySplitView>,
        /// The window's content: the browse split view, or the viewer, which fills the window.
        #[template_child]
        pub pages: TemplateChild<gtk::Stack>,
        #[template_child]
        pub message_layer: TemplateChild<gtk::Overlay>,
        /// The messages over the window, made once the template is built.
        pub messages: std::cell::OnceCell<MessageOverlay>,
        /// The list of the keybindings in force, made when it is first wanted.
        pub(super) keybinds: std::cell::OnceCell<KeybindsOverlay>,
        /// The sample notification shown while the notification element is being edited.
        pub(super) message_preview: Cell<Option<MessageId>>,
        #[template_child]
        pub viewer: TemplateChild<MediaViewer>,
        #[template_child]
        pub bookmarks_expander: TemplateChild<gtk::Expander>,
        #[template_child]
        pub bookmarks_list: TemplateChild<gtk::ListBox>,
        #[template_child]
        pub locations_expander: TemplateChild<gtk::Expander>,
        /// The mounted volumes and the places plugins offer.
        #[template_child]
        pub locations_list: TemplateChild<gtk::ListBox>,
        /// Where each row of `locations_list` goes, in their order.
        pub(super) locations: RefCell<Vec<Location>>,
        #[template_child]
        pub playlist_split: TemplateChild<OverlaySplitView>,
        /// The sidebar on the end side that holds a plugin's chat, outside the playlist's.
        #[template_child]
        pub chat_split: TemplateChild<OverlaySplitView>,
        /// Where plugin panels in the `browse.sidebar` slot are added.
        #[template_child]
        pub chat_panels: TemplateChild<gtk::Box>,
        /// The window the playlist is in while it is taken out of the window, if it is.
        pub(super) playlist_window: RefCell<Option<adw::Window>>,
        /// The header of that window, which its header style setting changes.
        pub(super) playlist_header: RefCell<Option<adw::HeaderBar>>,
        /// The playlist in the sidebar, made once the template is built.
        pub(super) playlist_panel: std::cell::OnceCell<PlaylistPanel>,
        #[template_child]
        pub filesystem_expander: TemplateChild<gtk::Expander>,
        /// The bottom of the sidebar, where plugin panels are added.
        #[template_child]
        pub plugin_panels: TemplateChild<gtk::Box>,
        /// The header's main menu, which gets a section for plugin menu items.
        #[template_child]
        pub menu_button: TemplateChild<gtk::MenuButton>,
        /// The browse view's sort and view options menu.
        #[template_child]
        pub sort_button: TemplateChild<gtk::MenuButton>,
        /// The position of that section, so a reload can remove it before adding a new one.
        pub(super) plugin_menu_section: Cell<Option<u32>>,
        #[template_child]
        pub filesystem_root_button: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        pub filesystem_home_button: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        pub sidebar_header_toggle: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        pub content_sidebar_toggle: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        pub content_revealer: TemplateChild<gtk::Revealer>,
        #[template_child]
        pub navigation: TemplateChild<NavigationBar>,
        #[template_child]
        pub browse_search_button: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        pub browse_search_bar: TemplateChild<gtk::SearchBar>,
        #[template_child]
        pub images_button: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        pub videos_button: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        pub favourites_button: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        pub title_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub path_bar: TemplateChild<PathBar>,
        #[template_child]
        pub location_entry: TemplateChild<gtk::Entry>,
        #[template_child]
        pub tab_view: TemplateChild<adw::TabView>,
        #[template_child]
        pub tab_bar: TemplateChild<adw::TabBar>,
        /// What each tab shows when it is not the active one, keyed by tab id.
        pub(super) tabs: RefCell<BTreeMap<u64, TabState>>,
        /// The tab whose state is in the widgets now.
        pub(super) active_tab: Cell<Option<u64>>,
        pub(super) next_tab: Cell<u64>,
        /// The folder the window shows. Every navigation goes through `Window::navigate`.
        pub(super) current_path: RefCell<Option<Location>>,
        /// Bumped by every navigation that actually changes folder, so an async folder walk started
        /// before the latest navigation knows its answer is stale.
        pub(super) navigation_generation: Cell<u64>,
        /// Set while the window pushes a path into its widgets, so the signals that come back are ignored.
        pub(super) updating: Cell<bool>,
        /// Whether the viewer is showing, in place of the browse view.
        pub(super) viewer_open: Cell<bool>,
        /// Whether the viewer is showing the playlist, rather than the folder's items. The viewer then has nothing to
        /// do with the folder the window shows, which stays as it was.
        pub(super) playlist_playing: Cell<bool>,
        /// Where the viewer last played from, so the toggle key brings that back even after the viewer was closed.
        pub(super) last_playback: Cell<PlaybackSource>,
        /// Whether the playlist's sidebar is open. It is kept as the sidebar opens and closes, and the sidebar is then
        /// put beside whichever page is shown.
        pub(super) playlist_shown: Cell<bool>,
        /// Whether the viewer made the window fullscreen when it opened, so closing it leaves fullscreen again.
        pub(super) viewer_fullscreened: Cell<bool>,
        /// The context the bottom gradient marks. It is kept when the focus moves somewhere that is none of them, such
        /// as a popover, so the gradient stays put rather than blinking with the focus.
        pub(super) active_context: Cell<Option<FocusPane>>,
        /// The accent line over the bottom of the active context, and the pane it is laid along.
        pub(super) context_line: std::cell::OnceCell<gtk::Box>,
        pub(super) line_target: RefCell<Option<glib::WeakRef<gtk::Widget>>>,
        /// The keybinding handler, detached when the window closes.
        pub(super) key_handler: std::cell::OnceCell<ActionKeyHandler>,
        pub(super) settings: std::cell::OnceCell<Settings>,
        /// The settings connections behind the window's toggle actions, ended when the window is destroyed, so no
        /// later change can reach the actions while they are being torn down.
        pub(super) action_guards: RefCell<Vec<GuardHandle>>,
        /// Every other settings connection this window makes, ended when the window is destroyed.
        /// `Settings` outlives windows, so an unstored handler would fire (and accumulate) forever.
        pub(super) settings_handlers: RefCell<Vec<ChangedHandler>>,
        /// The size handlers on the window's current surface, ended when it is replaced or the window dies.
        pub(super) surface_handlers: RefCell<Vec<(gdk::Surface, glib::SignalHandlerId)>>,
        /// The preferences dialog while it is open, so activating Preferences again raises it instead of
        /// building (and leaking the settings handlers of) a second one.
        pub(super) preferences_dialog: RefCell<Option<glib::WeakRef<PreferencesDialog>>>,
        /// Where the preferences dialog last stood (a section, or a section and tab in it), reopened there
        /// by default.
        pub(super) preferences_target: RefCell<Option<String>>,
        /// The search bar under the header, which filters the browse view of the tab shown.
        pub(super) browse_search: std::cell::OnceCell<BrowseSearch>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Window {
        const NAME: &'static str = "RsimgvWindow";
        type Type = super::Window;
        type ParentType = adw::ApplicationWindow;

        fn class_init(klass: &mut Self::Class) {
            // The template references these custom types, so they must be registered first.
            FsTree::static_type();
            OverlaySplitView::static_type();
            NavigationBar::static_type();
            PathBar::static_type();
            HeaderBar::static_type();
            BrowseView::static_type();
            MediaViewer::static_type();
            klass.bind_template();
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for Window {}
    impl WidgetImpl for Window {}
    impl WindowImpl for Window {}
    impl ApplicationWindowImpl for Window {}
    impl AdwApplicationWindowImpl for Window {}
}

glib::wrapper! {
    pub struct Window(ObjectSubclass<imp::Window>)
        @extends adw::ApplicationWindow, gtk::ApplicationWindow, gtk::Window, gtk::Widget,
        @implements gio::ActionGroup, gio::ActionMap, gtk::Accessible, gtk::Buildable,
                    gtk::ConstraintTarget, gtk::Native, gtk::Root, gtk::ShortcutManager;
}

/// Where `Window::open_path` shows a path: in the tab the window is showing, or in a new tab, which is
/// activated or not.
#[derive(Clone, Copy, Debug)]
pub enum Destination {
    CurrentTab,
    NewTab { activate: bool },
}

impl Window {
    pub fn new(app: &adw::Application, settings: &Settings) -> Self {
        let window: Self = glib::Object::builder().property("application", app).build();
        let imp = window.imp();
        let _ = imp.settings.set(settings.clone());
        window.bind_pointer();

        // The window opens at the size and state it had when it was last closed.
        window.set_default_size(settings.int("window.width"), settings.int("window.height"));
        if settings.boolean("window.maximized") {
            window.maximize();
        }
        // Save as the window changes, not only on close. A size change arrives on every step of a
        // drag, so each save waits until the changes stop.
        let pending: Rc<Cell<Option<glib::SourceId>>> = Rc::new(Cell::new(None));
        let schedule: Rc<dyn Fn(&Window)> = {
            let settings = settings.clone();
            let pending = pending.clone();
            Rc::new(move |window: &Window| schedule_window_save(window, &settings, &pending))
        };
        window.connect_maximized_notify({
            let schedule = schedule.clone();
            move |window| schedule(window)
        });
        window.connect_realize(move |window| {
            let Some(surface) = window.surface() else { return };
            // A re-realize (a new surface, e.g. moving displays) must not stack another pair of
            // handlers on top of the previous surface's: end those first.
            for (old_surface, id) in window.imp().surface_handlers.take() {
                old_surface.disconnect(id);
            }
            let weak = window.downgrade();
            let schedule_width = schedule.clone();
            let weak_width = weak.clone();
            let width_id = surface.connect_width_notify(move |_| {
                if let Some(window) = weak_width.upgrade() {
                    schedule_width(&window);
                }
            });
            let schedule_height = schedule.clone();
            let height_id = surface.connect_height_notify(move |_| {
                if let Some(window) = weak.upgrade() {
                    schedule_height(&window);
                }
            });
            window.imp().surface_handlers.borrow_mut().extend([(surface.clone(), width_id), (surface, height_id)]);
        });
        let settings_on_close = settings.clone();
        window.connect_close_request(move |window| {
            save_window_state(window, &settings_on_close);
            // The item shown keeps where it was left, as leaving it would.
            window.imp().viewer.close();
            if let Some(keys) = window.imp().key_handler.get() {
                keys.uninstall();
            }
            // A playlist in a window of its own closes with the window it belongs to.
            if let Some(detached) = window.imp().playlist_window.take() {
                detached.destroy();
            }
            glib::Propagation::Proceed
        });
        // The settings connections behind the window's toggle actions end here, so no later change can reach the
        // actions while they are being torn down. The actions leave the window's map too, so setting their state
        // can never notify a group that is already gone. The window is passed by the signal, which holds it while
        // this runs.
        window.connect_destroy(move |window| {
            // This window's mpv slots go with it, releasing its players; no other window's is touched.
            crate::mpv::release_window_slots(window.upcast_ref::<glib::Object>());
            for guard in window.imp().action_guards.take() {
                guard.disconnect();
            }
            if let Some(settings) = window.imp().settings.get() {
                for handler in window.imp().settings_handlers.take() {
                    settings.disconnect(handler);
                }
            }
            for (surface, id) in window.imp().surface_handlers.take() {
                surface.disconnect(id);
            }
            window.remove_action("show-hidden");
            window.remove_action("show-directories");
            window.remove_action("playlist-repeat");
            window.remove_action("sort-by");
            window.remove_action("sort-order");
            for (_, action, _, _, _) in crate::ui::playlist_panel::COLUMNS {
                window.remove_action(action);
            }
        });
        let tree = (*imp.tree).clone();
        let split = (*imp.split).clone();
        // Two toggles show and hide the sidebar: one in the sidebar's header, and one in the main
        // header, which is hidden while the sidebar is open. Both follow the split view's state.
        let toggles = [(*imp.sidebar_header_toggle).clone(), (*imp.content_sidebar_toggle).clone()];
        for toggle in &toggles {
            let split = split.downgrade();
            toggle.connect_toggled(move |button| {
                if let Some(split) = split.upgrade() {
                    split.set_show_sidebar(button.is_active());
                }
            });
        }
        let weak_toggles = [toggles[0].downgrade(), toggles[1].downgrade()];
        let content_revealer = (*imp.content_revealer).downgrade();
        let show_state = move |shown: bool| {
            for toggle in &weak_toggles {
                if let Some(toggle) = toggle.upgrade() {
                    toggle.set_active(shown);
                }
            }
            if let Some(content_revealer) = content_revealer.upgrade() {
                content_revealer.set_reveal_child(!shown);
            }
        };
        show_state(split.show_sidebar());
        split.connect_show_sidebar_changed(move |_, shown| show_state(shown));

        if let Err(err) = tree.set_root_path(&Location::local("/")) {
            eprintln!("rsimgv: {err:#}");
        }

        // Settings drive the view: the browse view's properties and the tree follow their keys, and
        // the menu's "Show Hidden Directories" item is an action bound to its key.
        settings.bind("browse.collapse-on-navigate", &tree, "collapse-on-navigate").build();
        settings.bind("browse.tree-monitoring", &tree, "monitoring").build();
        settings.bind("window.sidebar.bookmarks-expanded", &*imp.bookmarks_expander, "expanded").build();
        settings.bind("window.sidebar.filesystem-expanded", &*imp.filesystem_expander, "expanded").build();
        tree.set_show_hidden(settings.boolean("browse.show-hidden"));
        // The settings connections below capture only weak references to this window's widgets, and
        // their handles are kept in `imp.settings_handlers` so they end with the window (see destroy).
        let handlers = &window.imp().settings_handlers;
        handlers.borrow_mut().push(settings.connect_changed("playlist.window.headerbar", {
            let weak = window.downgrade();
            move |settings, _| {
                if let Some(window) = weak.upgrade() {
                    if let Some(header) = window.imp().playlist_header.borrow().as_ref() {
                        apply_playlist_header_style(header, &settings.string("playlist.window.headerbar"));
                    }
                }
            }
        }));
        let tree_for_settings = tree.downgrade();
        handlers.borrow_mut().push(settings.connect_changed("browse.show-hidden", move |settings, _| {
            if let Some(tree) = tree_for_settings.upgrade() {
                tree.set_show_hidden(settings.boolean("browse.show-hidden"));
            }
        }));
        window.add_action(&{
            let (show_hidden, guard) = settings.create_toggle_action("browse.show-hidden", "show-hidden");
            window.imp().action_guards.borrow_mut().push(guard);
            show_hidden
        });
        add_sort_action(&window, settings, "sort-by", "browse.sort.by");
        add_sort_action(&window, settings, "sort-order", "browse.sort.order");
        handlers.borrow_mut().push(settings.connect_changed("browse.sort.remember-per-folder", {
            let weak = window.downgrade();
            move |_, _| {
                if let Some(window) = weak.upgrade() {
                    window.apply_sort_settings();
                }
            }
        }));
        add_show_directories_action(&window, settings);
        settings.bind("browse.show-images", &*window.imp().images_button, "active").build();
        settings.bind("browse.show-videos", &*window.imp().videos_button, "active").build();
        settings.bind("browse.favourites-only", &*window.imp().favourites_button, "active").build();
        // The search bar filters the browse view of the tab shown, and its header button shows and hides it.
        let search_weak = window.downgrade();
        let browse_search = BrowseSearch::new(&window.imp().browse_search_bar, move |search| {
            if let Some(window) = search_weak.upgrade() {
                window.with_browse(|view| view.set_search(search));
            }
        });
        window
            .imp()
            .browse_search_bar
            .bind_property("search-mode-enabled", &*window.imp().browse_search_button, "active")
            .bidirectional()
            .sync_create()
            .build();
        let _ = window.imp().browse_search.set(browse_search);

        window.add_context_actions();
        window.add_tab_actions();
        window.add_binding_actions();
        window.add_playlist_actions(settings);
        // The menus in the template show the shortcuts of their actions, and are rebuilt when the bindings change.
        for button in [&window.imp().menu_button, &window.imp().sort_button] {
            if let Some(menu) = button.menu_model().and_then(|model| model.downcast::<gio::Menu>().ok()) {
                menus::track(&menu);
            }
        }
        let keys = ActionKeyHandler::install(&window);
        let _ = window.imp().key_handler.set(keys);
        window.connect_sources();
        window.refresh_bookmarks();
        window.watch_locations();
        let panel = PlaylistPanel::new(settings);
        let _ = window.imp().playlist_panel.set(panel);
        window.sync_sort_actions();
        window.setup_playlist_splits(settings);
        window.setup_chat_split(settings);
        window.setup_context_line();
        GtkWindowExt::connect_focus_widget_notify(&window, |window| window.update_context_highlights());
        if settings.boolean("playlist.detached") {
            window.detach_playlist(settings);
        }
        window.imp().viewer.set_use_mpv(settings.string("video.backend") == "mpv");
        window.imp().viewer.set_mpv_options(&settings.string("video.mpv.args"));
        crate::mpv::set_render_with_opengl(settings.boolean("video.mpv.opengl"));
        handlers.borrow_mut().push(settings.connect_changed("video.mpv.opengl", |settings, _| {
            crate::mpv::set_render_with_opengl(settings.boolean("video.mpv.opengl"));
        }));
        // One mpv.conf subscription per window, fanned out to every live window; the watcher's guard is the viewer,
        // which dies with the window, and the subscription also ends here on destroy.
        let config_watch = crate::mpv::watch_config(window.imp().viewer.downgrade(), {
            let weak = window.imp().viewer.downgrade();
            move || {
                if let Some(viewer) = weak.upgrade() {
                    viewer.reload_video();
                }
            }
        });
        window.connect_destroy(move |_| crate::mpv::unwatch_config(config_watch));
        handlers.borrow_mut().push(settings.connect_changed("video.mpv.args", {
            let weak = window.downgrade();
            move |settings, _| {
                if let Some(window) = weak.upgrade() {
                    window.imp().viewer.set_mpv_options(&settings.string("video.mpv.args"));
                }
            }
        }));
        handlers.borrow_mut().push(settings.connect_changed("video.backend", {
            let weak = window.downgrade();
            move |settings, _| {
                if let Some(window) = weak.upgrade() {
                    window.imp().viewer.set_use_mpv(settings.string("video.backend") == "mpv");
                }
            }
        }));
        window.apply_viewer_settings(settings);
        for key in VIEWER_SETTINGS {
            handlers.borrow_mut().push(settings.connect_changed(key, {
                let weak = window.downgrade();
                move |settings, _| {
                    if let Some(window) = weak.upgrade() {
                        window.apply_viewer_settings(settings);
                    }
                }
            }));
        }
        // Turning SVP on or off, by its key or in the preferences, is said over the window. The setting is written on
        // other changes too, so only a change of its value counts.
        let svp_was_on = Cell::new(settings.boolean("video.svp.enabled"));
        handlers.borrow_mut().push(settings.connect_changed("video.svp.enabled", {
            let weak = window.downgrade();
            move |settings, _| {
                let on = settings.boolean("video.svp.enabled");
                if svp_was_on.replace(on) != on {
                    if let Some(window) = weak.upgrade() {
                        window.notify(if on { "SVP on" } else { "SVP off" });
                    }
                }
            }
        }));
        imp.viewer.connect_item_changed({
            let weak = window.downgrade();
            move |_, path| {
                if let Some(window) = weak.upgrade() {
                    crate::plugins::queue_event(
                        "viewer.item_changed",
                        location_event(path),
                    );
                    window.update_title();
                    window.refresh_keybinds_overlay();
                }
            }
        });
        let width = settings.int("window.sidebar.width");
        imp.split.set_user_sidebar_width((width > 0).then_some(width));
        // In fullscreen the viewer's header floats over the picture and hides; otherwise it sits above it.
        imp.viewer.set_fullscreen(window.is_fullscreen());
        window.connect_fullscreened_notify(|window| window.imp().viewer.set_fullscreen(window.is_fullscreen()));
        let apply_thumbnail_bar = {
            let weak = window.downgrade();
            move |settings: &Settings, _: &str| {
                let Some(window) = weak.upgrade() else { return };
                window.imp().viewer.set_thumbnail_bar(
                    side_from_name(&settings.string("viewer.thumbnail-bar.side")),
                    settings.boolean("viewer.thumbnail-bar.shown"),
                    settings.boolean("viewer.thumbnail-bar.overlay"),
                    settings.boolean("viewer.thumbnail-bar.pinned"),
                );
                window.imp().viewer.set_thumbnail_size(settings.int("viewer.thumbnail-bar.size"));
                window.imp().viewer.set_thumbnail_label_display(LabelDisplay::from_name(&settings.string("viewer.thumbnail-bar.names")));
            }
        };
        apply_thumbnail_bar(settings, "viewer.thumbnail-bar.side");
        for key in [
            "viewer.thumbnail-bar.side",
            "viewer.thumbnail-bar.shown",
            "viewer.thumbnail-bar.size",
            "viewer.thumbnail-bar.overlay",
            "viewer.thumbnail-bar.pinned",
            "viewer.thumbnail-bar.names",
        ] {
            handlers.borrow_mut().push(settings.connect_changed(key, apply_thumbnail_bar.clone()));
        }
        // Remote titles are shown in the browse view through its bound property, and here in the playlist,
        // which has no such property. The thumbnail bar has its own choice, under Show filenames.
        handlers.borrow_mut().push(settings.connect_changed("browse.remote-titles", {
            let weak = window.downgrade();
            move |_settings, _| {
                let Some(window) = weak.upgrade() else { return };
                for other in window.app_windows() {
                    if let Some(panel) = other.imp().playlist_panel.get() {
                        panel.refresh();
                    }
                }
            }
        }));
        imp.viewer.set_preloading(settings.boolean("image.preloading"));
        handlers.borrow_mut().push(settings.connect_changed("image.preloading", {
            let weak = window.downgrade();
            move |settings, key| {
                if let Some(window) = weak.upgrade() {
                    window.imp().viewer.set_preloading(settings.boolean(key));
                }
            }
        }));
        imp.viewer.connect_thumbnail_side_requested({
            let settings = settings.clone();
            move |_, side| {
                let _ = settings.set_string("viewer.thumbnail-bar.side", side);
            }
        });
        imp.viewer.thumbnail_bar().connect_pin_toggled({
            let settings = settings.clone();
            move |_, on| {
                let _ = settings.set_boolean("viewer.thumbnail-bar.pinned", on);
            }
        });
        imp.viewer.thumbnail_bar().connect_overlay_toggled({
            let settings = settings.clone();
            move |_, on| {
                let _ = settings.set_boolean("viewer.thumbnail-bar.overlay", on);
            }
        });
        let weak = window.downgrade();
        let preview_watch = super::media_overlay::watch_preview(weak.clone(), move || {
            if let Some(window) = weak.upgrade() {
                window.preview_messages();
            }
        });
        // The watch ends with the window, so the overlay's list holds no dead entry for it.
        window.connect_destroy(move |_| super::media_overlay::unwatch_preview(preview_watch));
        imp.viewer.connect_favourite_changed({
            let weak = window.downgrade();
            move |_| {
                if let Some(window) = weak.upgrade() {
                    window.refresh_favourites();
                }
            }
        });
        imp.viewer.connect_notification_requested({
            let weak = window.downgrade();
            move |_, text, error| {
                if let Some(window) = weak.upgrade() {
                    if error {
                        window.notify_error(text);
                    } else {
                        window.notify(text);
                    }
                }
            }
        });
        imp.viewer.connect_controls_layout_changed({
            let settings = settings.clone();
            move |_, x, y, width| {
                let _ = settings.set_double("video.controls.x", x);
                let _ = settings.set_double("video.controls.y", y);
                let _ = settings.set_double("video.controls.width", width);
            }
        });
        imp.viewer.connect_thumbnail_size_requested({
            let settings = settings.clone();
            move |_, size| {
                let _ = settings.set_int("viewer.thumbnail-bar.size", size);
            }
        });
        // Ctrl and the wheel over the browse view resize its items, a step per notch; a smooth scroll
        // adds up until it makes a notch.
        let scroll = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);
        scroll.set_propagation_phase(gtk::PropagationPhase::Capture);
        let pending = std::rc::Rc::new(std::cell::Cell::new(0.0_f64));
        scroll.connect_scroll({
            let weak = window.downgrade();
            move |controller, _, dy| {
                let Some(window) = weak.upgrade() else { return glib::Propagation::Proceed };
                if !controller.current_event_state().contains(gdk::ModifierType::CONTROL_MASK) {
                    return glib::Propagation::Proceed;
                }
                let total = pending.get() + dy;
                let notches = total.trunc();
                pending.set(total - notches);
                if notches != 0.0 {
                    window.resize_items(-(notches as i32) * THUMBNAIL_STEP);
                }
                glib::Propagation::Stop
            }
        });
        imp.tab_view.add_controller(scroll);
        window.navigate(&start_location(settings));
        window.reselect_last_file(settings);
        crate::plugins::build_panels(&window);
        crate::plugins::build_menu(&window);
        window
    }

    /// Reselects the `start.last-file` setting once the folder lists, if the window started in its folder.
    fn reselect_last_file(&self, settings: &Settings) {
        if settings.string("start.location") != "last" {
            return;
        }
        let file = Location::from_stored(&settings.string("start.last-file"));
        let Some(file_folder) = file.parent() else { return };
        if self.current_path().as_ref() != Some(&file_folder) {
            return;
        }
        if let Some(view) = self.active_browse() {
            let file = file.to_stored();
            view.set_pending(&file_folder, move |view: &BrowseView| {
                view.select_named(&file);
            });
        }
    }

    /// The folder the window shows, or `None` before the first navigation.
    pub fn current_path(&self) -> Option<Location> {
        self.imp().current_path.borrow().clone()
    }

    /// The overlay over the viewer's picture, where plugin panels in the `viewer.overlay` slot are added.
    pub fn viewer_overlay(&self) -> gtk::Overlay {
        self.imp().viewer.overlay()
    }

    /// The box at the bottom of the sidebar where plugin panels are added.
    pub fn plugin_panel_host(&self) -> gtk::Box {
        self.imp().plugin_panels.clone()
    }

    /// The box in the chat sidebar, where plugin panels in the `browse.sidebar` slot are added.
    pub fn browse_sidebar_host(&self) -> gtk::Box {
        self.imp().chat_panels.clone()
    }

    /// Opens the chat sidebar while a panel in it is shown, and closes it when none is, so a plugin that hides its
    /// panel does not leave an empty sidebar.
    pub fn update_chat_sidebar(&self) {
        let imp = self.imp();
        let mut child = imp.chat_panels.first_child();
        let mut any = false;
        while let Some(panel) = child {
            any |= panel.is_visible();
            child = panel.next_sibling();
        }
        imp.chat_split.set_show_sidebar(any);
    }

    /// Sets up the chat sidebar: on the end side, wide enough to hold a conversation, and as wide as it was last left.
    /// Closing it, as clicking outside it does when the window is narrow, hides the panels in it.
    fn setup_chat_split(&self, settings: &Settings) {
        let imp = self.imp();
        let split = (*imp.chat_split).clone();
        split.set_sidebar_position(gtk::PackType::End);
        split.set_min_sidebar_width(300);
        split.set_max_sidebar_width(800);
        split.set_enable_show_gesture(false);
        split.set_enable_hide_gesture(false);
        let width = settings.int("window.chat-width");
        split.set_user_sidebar_width((width > 0).then_some(width));
        split.set_show_sidebar(false);
        split.connect_show_sidebar_changed({
            let weak = self.downgrade();
            move |_, shown| {
                if shown {
                    return;
                }
                let Some(window) = weak.upgrade() else { return };
                let mut child = window.imp().chat_panels.first_child();
                while let Some(panel) = child {
                    panel.set_visible(false);
                    child = panel.next_sibling();
                }
            }
        });
    }

    /// The window's main menu, which plugin items are appended to.
    pub fn plugin_menu(&self) -> Option<gio::Menu> {
        self.imp().menu_button.menu_model().and_then(|model| model.downcast::<gio::Menu>().ok())
    }

    pub fn plugin_menu_section(&self) -> Option<u32> {
        self.imp().plugin_menu_section.get()
    }

    pub fn set_plugin_menu_section(&self, index: Option<u32>) {
        self.imp().plugin_menu_section.set(index);
    }

    /// Records `folder`, the one the browser has open, as the last folder, for the window to open at when `start.location`
    /// is `last`. The last file stays only if it is in that folder, as it is the last one played there.
    fn remember_directory(&self, folder: &Location) {
        let Some(settings) = self.imp().settings.get() else { return };
        if settings.string("start.location") != "last" {
            return;
        }
        let _ = settings.set_string("start.last-directory", &folder.to_stored());
        let file = Location::from_stored(&settings.string("start.last-file"));
        if file.parent().as_ref() != Some(folder) {
            let _ = settings.set_string("start.last-file", "");
        }
    }

    /// Records `file` as the last file played, if it is in the folder the browser has open, which is the only one the last
    /// file is kept for.
    fn remember_file(&self, file: &Location) {
        let Some(settings) = self.imp().settings.get() else { return };
        if settings.string("start.location") != "last" || file.parent() != self.current_path() {
            return;
        }
        let _ = settings.set_string("start.last-file", &file.to_stored());
    }

    /// Makes `path` the window's folder. This is the only way the folder changes: it records the
    /// visit in the history and sets the path on the path bar, the tree, the browse list and its
    /// label. Returns `false`, changing nothing, if `path` is not a directory.
    pub fn navigate(&self, path: &Location) -> bool {
        self.navigate_with(path, Reveal::Expand)
    }

    fn navigate_with(&self, path: &Location, reveal: Reveal) -> bool {
        let imp = self.imp();
        if imp.updating.get() {
            return false;
        }
        if imp.current_path.borrow().as_ref() == Some(path) {
            return true;
        }
        // A remote place nothing is known of yet is taken to be a folder, and its listing says if it is not.
        let known = crate::fs::known_dir(path);
        if known == Some(false) || (known.is_none() && path.is_local()) {
            eprintln!("rsimgv: {} is not a folder", path.display());
            return false;
        }
        imp.navigation_generation.set(imp.navigation_generation.get().wrapping_add(1));
        self.remember_directory(path);

        // With no tab open, navigating opens one at the folder and activates it.
        if imp.tab_view.n_pages() == 0 {
            self.open_tab(path);
            match reveal {
                Reveal::Expand => imp.tree.reveal_path(path),
                Reveal::SelectOnly => imp.tree.reveal_path_selecting_only(path),
            }
            crate::plugins::queue_event("folder.navigated", location_event(path));
            return true;
        }

        imp.updating.set(true);
        imp.navigation.set_location(path);
        self.show_path(path);
        match reveal {
            Reveal::Expand => imp.tree.reveal_path(path),
            Reveal::SelectOnly => imp.tree.reveal_path_selecting_only(path),
        }
        imp.updating.set(false);
        crate::plugins::queue_event("folder.navigated", location_event(path));
        true
    }

    /// The actions behind the context menus. Each takes the path it works on as its parameter.
    fn add_context_actions(&self) {
        let weak = self.downgrade();
        for name in ["open-path", "open-in-new-tab", "open-in-new-window", "copy-path", "show-properties", "rename-bookmark", "remove-bookmark"] {
            let action = gio::SimpleAction::new(name, Some(glib::VariantTy::STRING));
            let weak = weak.clone();
            action.connect_activate(move |_, parameter| {
                let (Some(window), Some(path)) = (weak.upgrade(), parameter.and_then(|p| p.get::<String>())) else {
                    return;
                };
                let path = Location::from_stored(&path);
                match name {
                    "open-path" => {
                        window.navigate(&path);
                    }
                    "open-in-new-tab" if crate::fs::known_dir(&path) != Some(false) => window.open_background_tab(&path),
                    "open-in-new-window" => window.open_in_new_window(&path),
                    "copy-path" => window.clipboard().set_text(&path.to_stored()),
                    "show-properties" => window.show_properties(vec![path]),
                    "rename-bookmark" => window.ask_bookmark_name("Rename Bookmark", path),
                    "remove-bookmark" => window.remove_bookmark(&path),
                    _ => {}
                }
            });
            self.add_action(&action);
        }
        // The properties of several items at once: the marked ones, when the menu is on one of them.
        let action = gio::SimpleAction::new("show-properties-of", Some(glib::VariantTy::STRING_ARRAY));
        action.connect_activate({
            let weak = weak.clone();
            move |_, parameter| {
                let (Some(window), Some(paths)) = (weak.upgrade(), parameter.and_then(|p| p.get::<Vec<String>>())) else {
                    return;
                };
                window.show_properties(paths.into_iter().map(|text| Location::from_stored(&text)).collect());
            }
        });
        self.add_action(&action);
    }

    /// The actions behind the tab context menu. Each takes the id of the tab it works on.
    fn add_tab_actions(&self) {
        let weak = self.downgrade();
        for name in ["tab-duplicate", "tab-new-window", "tab-copy-path", "tab-close-others", "tab-close"] {
            let action = gio::SimpleAction::new(name, Some(glib::VariantTy::UINT64));
            let weak = weak.clone();
            action.connect_activate(move |_, parameter| {
                let (Some(window), Some(id)) = (weak.upgrade(), parameter.and_then(|p| p.get::<u64>())) else {
                    return;
                };
                let Some(page) = window.page_for_tab(id) else { return };
                let path = window.tab_path(id);
                match name {
                    "tab-duplicate" => {
                        if let Some(path) = path {
                            window.open_tab(&path);
                        }
                    }
                    "tab-new-window" => {
                        if let Some(path) = path {
                            window.open_in_new_window(&path);
                        }
                    }
                    "tab-copy-path" => {
                        if let Some(path) = path {
                            window.clipboard().set_text(&path.to_stored());
                        }
                    }
                    "tab-close-others" => {
                        let tab_view = window.imp().tab_view.clone();
                        for other in tab_view.pages().iter::<adw::TabPage>().flatten() {
                            if other != page {
                                tab_view.close_page(&other);
                            }
                        }
                    }
                    "tab-close" => window.imp().tab_view.close_page(&page),
                    _ => {}
                }
            });
            self.add_action(&action);
        }
    }

    /// The page of the tab with `id`.
    fn page_for_tab(&self, id: u64) -> Option<adw::TabPage> {
        let tab_view = &self.imp().tab_view;
        (0..tab_view.n_pages())
            .map(|position| tab_view.nth_page(position))
            .find(|page| tab_id(page) == Some(id))
    }

    /// The folder a tab shows: the current one for the active tab, the saved one otherwise.
    fn tab_path(&self, id: u64) -> Option<Location> {
        let imp = self.imp();
        if imp.active_tab.get() == Some(id) {
            self.current_path()
        } else {
            imp.tabs.borrow().get(&id).and_then(|state| state.path.clone())
        }
    }

    /// Shows a context menu for a folder or file at (`x`, `y`) within `parent`. Folders can be opened in a tab or a window.
    fn show_context_menu(&self, parent: &gtk::Widget, path: &Location, is_dir: bool, x: f64, y: f64) {
        let item = |label: &str, action: &str| path_menu_item(label, action, path);
        let menu = gio::Menu::new();
        if is_dir {
            menu.append_item(&item("Open", "win.open-path"));
            menu.append_item(&item("Open in New Tab", "win.open-in-new-tab"));
            menu.append_item(&item("Open in New Window", "win.open-in-new-window"));
        }
        let targets = self.context_targets(path);
        let details = gio::Menu::new();
        details.append_item(&item("Copy Path", "win.copy-path"));
        details.append_item(&menus::targeted("Properties", "win.show-properties-of", &targets.to_variant()));
        let playlist_section = gio::Menu::new();
        for (label, action) in playlist_menu_items(path, is_dir, targets.len()) {
            playlist_section.append_item(&menus::targeted(label, action, &targets.to_variant()));
        }
        if playlist_section.n_items() > 0 {
            menu.append_section(None, &playlist_section);
        }
        menu.append_section(None, &details);
        popup_menu(parent, &menu, x, y);
    }

    /// Shows a context menu for the bookmark of `path`, for a press at (`x`, `y`) within its row. The menu belongs
    /// to the list rather than the row, because removing the bookmark rebuilds the rows.
    fn show_bookmark_menu(&self, row: &gtk::Widget, path: &Location, x: f64, y: f64) {
        let list = &self.imp().bookmarks_list;
        let point = gtk::graphene::Point::new(x as f32, y as f32);
        let (x, y) = row.compute_point(&**list, &point).map_or((x, y), |p| (f64::from(p.x()), f64::from(p.y())));

        let item = |label: &str, action: &str| path_menu_item(label, action, path);
        let menu = gio::Menu::new();
        let open = gio::Menu::new();
        open.append_item(&item("Open in New Tab", "win.open-in-new-tab"));
        open.append_item(&item("Open in New Window", "win.open-in-new-window"));
        menu.append_section(None, &open);
        let bookmark = gio::Menu::new();
        bookmark.append_item(&item("Rename…", "win.rename-bookmark"));
        bookmark.append_item(&item("Remove", "win.remove-bookmark"));
        menu.append_section(None, &bookmark);
        let details = gio::Menu::new();
        details.append_item(&item("Copy Path", "win.copy-path"));
        details.append_item(&item("Properties", "win.show-properties"));
        menu.append_section(None, &details);
        popup_menu(list.upcast_ref(), &menu, x, y);
    }

    /// The items a context menu on `path` acts on, as text: every marked item if it is one of them, else `path` alone.
    fn context_targets(&self, path: &Location) -> Vec<String> {
        let marked = self.active_browse().map(|browse| browse.marked_paths()).unwrap_or_default();
        let paths = if marked.iter().any(|item| item == path) { marked } else { vec![path.clone()] };
        paths.iter().map(|path| path.to_stored()).collect()
    }

    /// Opens a second window at `path`.
    fn open_in_new_window(&self, path: &Location) {
        let Some(app) = self.application().and_downcast::<adw::Application>() else { return };
        let Some(settings) = self.imp().settings.get() else { return };
        let window = Window::new(&app, settings);
        window.navigate(path);
        gtk::prelude::GtkWindowExt::present(&window);
    }

    /// Shows the properties of `paths` in a dialog, over this window.
    fn show_properties(&self, paths: Vec<Location>) {
        if paths.is_empty() {
            return;
        }
        let weak = self.downgrade();
        super::properties::present(self, paths, self.current_path(), move |path| {
            // A link's target may be a file, in which case the folder it is in is the place to go.
            let folder = if crate::fs::known_dir(path) == Some(false) { path.parent() } else { Some(path.clone()) };
            if let (Some(window), Some(folder)) = (weak.upgrade(), folder) {
                window.navigate(&folder);
            }
        });
    }

    /// What the properties action is for: the marked items, or else the one under the cursor, or else, with nothing
    /// in the folder to point at, the folder itself.
    fn properties_targets(&self) -> Vec<Location> {
        let Some(browse) = self.active_browse() else { return Vec::new() };
        let marked = browse.marked_paths();
        if !marked.is_empty() {
            return marked.iter().map(crate::vfs::favourite_target).collect();
        }
        match (browse.path(), browse.selected_location()) {
            (_, Some(file)) => vec![crate::vfs::favourite_target(&file)],
            (Some(folder), None) => vec![folder],
            _ => Vec::new(),
        }
    }

    /// Roots the tree at `root`, and shows the folder in it if it lies under `root`. The folder itself does not change.
    fn set_tree_root(&self, root: &Location) {
        let imp = self.imp();
        if imp.tree.root_path().as_ref() == Some(root) {
            return;
        }
        if let Err(err) = imp.tree.set_root_path(root) {
            eprintln!("rsimgv: {err:#}");
            self.sync_tree_root_buttons();
            return;
        }
        if let Some(path) = self.current_path().filter(|path| path.starts_with(root)) {
            imp.tree.reveal_path(&path);
        }
    }

    /// Marks the header button of the root the tree has.
    fn sync_tree_root_buttons(&self) {
        let imp = self.imp();
        let root = imp.tree.root_path();
        imp.filesystem_root_button.set_active(root.as_ref() == Some(&Location::local("/")));
        imp.filesystem_home_button.set_active(root == Some(Location::local(glib::home_dir())));
    }

    /// Shows `path` in the path bar, the browse view, and the tab's title. It does not change the
    /// history or the tree; navigation and tab switching do that.
    fn show_path(&self, path: &Location) {
        let imp = self.imp();
        let previous = imp.current_path.replace(Some(path.clone()));
        if previous.as_ref() != Some(path) && self.viewer_is_open() && !imp.playlist_playing.get() {
            self.announce_folder(path);
        }
        if previous.as_ref() != Some(path) {
            self.mount_shown(path);
        }
        if let Err(err) = imp.path_bar.set_path(path) {
            eprintln!("rsimgv: {err:#}");
        }
        if let Some(browse) = self.active_browse() {
            if browse.path().as_ref() != Some(path) {
                // Once the folder lists, the item selected the last time this location was shown is selected again,
                // or else, going up to a parent, the item that leads to the folder shown before.
                let selected = imp.navigation.selected().or_else(|| previous.as_ref().and_then(|previous| child_toward(path, previous)));
                // A step to another folder with media has arranged which item to select, which the item remembered
                // for the folder does not replace.
                if let (Some(name), false) = (selected, browse.has_pending_for(path)) {
                    browse.set_pending(path, move |view| {
                        view.select_named(&name);
                    });
                }
                browse.set_path(path);
                self.apply_folder_sort(&browse);
            }
        }
        if let Some(page) = imp.tab_view.selected_page() {
            label_page(&page, path);
        }
        self.sync_bookmark_selection();
    }

    /// Shows `path` in the viewer, which steps through the pictures and videos `view` lists. A file the
    /// view does not list (one that is not a picture or video) is not shown.
    fn open_viewer(&self, view: &BrowseView, path: &Location) {
        if let Some(inside) = crate::fs::container_of(path) {
            self.navigate(&inside);
            return;
        }
        let paths = view.media_paths();
        let Some(index) = paths.iter().position(|listed| listed == path) else { return };
        self.remember_file(path);
        self.show_in_viewer(paths, index, false);
    }

    /// Shows the item at `index` of `paths` in the viewer, which steps through them. They are the playlist if `playlist`
    /// is set, and otherwise the items of the folder shown.
    fn show_in_viewer(&self, paths: Vec<Location>, index: usize, playlist: bool) {
        let imp = self.imp();
        imp.playlist_playing.set(playlist);
        imp.last_playback.set(if playlist { PlaybackSource::Playlist } else { PlaybackSource::Selection });
        if let (true, Some(path)) = (playlist, paths.get(index)) {
            self.read_length_when_played(path);
        }
        self.apply_folder_end();
        imp.viewer.show(paths, index);
        self.show_viewer_page();
    }

    /// Shows the viewer page, which holds the item loaded in the viewer, without loading it again.
    fn show_viewer_page(&self) {
        let imp = self.imp();
        imp.viewer_open.set(true);
        self.cover_browsers(true);
        self.place_playlist();
        self.refresh_message_host();
        self.refresh_keybinds_overlay();
        imp.pages.set_visible_child(&*imp.viewer);
        imp.viewer.grab_focus();
        self.update_context_highlights();
        if imp.settings.get().is_some_and(|settings| settings.boolean("viewer.open-fullscreen")) && !self.is_fullscreen() {
            self.fullscreen();
            imp.viewer_fullscreened.set(true);
        }
        self.update_title();
        if let Some(item) = self.viewer_item() {
            crate::plugins::queue_event("viewer.opened", location_event(&item.path));
        }
    }

    /// Shows the browse page, leaving whatever the viewer holds loaded for when it comes back.
    fn hide_viewer_page(&self) {
        let imp = self.imp();
        imp.viewer_open.set(false);
        // Leaving the viewer records the visit, whose views and watched time the browse items show:
        // show them again, since they were read when their cells were bound, before the visit.
        self.refresh_browse_info();
        self.cover_browsers(false);
        self.place_playlist();
        imp.playlist_playing.set(false);
        self.apply_folder_end();
        self.refresh_message_host();
        self.refresh_keybinds_overlay();
        imp.pages.set_visible_child(&*imp.split);
        if imp.viewer_fullscreened.take() {
            self.unfullscreen();
        }
        self.update_context_highlights();
        self.update_title();
    }

    /// Reads the length of the playlist item `path` when it is played, if the playlist does not read lengths in the
    /// background. The panel then shows it once it is read.
    fn read_length_when_played(&self, path: &Location) {
        let Some(settings) = self.imp().settings.get() else { return };
        if settings.boolean("playlist.fetch-in-background") {
            return;
        }
        let Some((mtime, size)) = stamp(path) else { return };
        let weak = self.downgrade();
        let info = MediaInfo::shared();
        let path = path.clone();
        let ready_path = path.clone();
        info.clone().request(&path, mtime, size, || true, move || {
            if let Some(window) = weak.upgrade() {
                if let Some(duration) = info.get(&ready_path, mtime, size).and_then(|metadata| metadata.duration) {
                    playlist::with(|list| list.set_duration(&ready_path, duration));
                }
                if let Some(panel) = window.imp().playlist_panel.get() {
                    panel.refresh();
                }
            }
        });
    }

    /// Returns from the viewer to the browse view, releasing what the viewer held. While a picture is being
    /// edited, the first Back leaves edit mode (stopping a crop selection first) instead of closing the viewer,
    /// asking what to do with unsaved changes first.
    fn close_viewer(&self) {
        let imp = self.imp();
        if imp.viewer.cancel_edit_crop() {
            return;
        }
        if imp.viewer.is_editing_image() {
            self.request_leave_image_edit();
            return;
        }
        imp.viewer.close();
        self.hide_viewer_page();
        crate::plugins::queue_event("viewer.closed", serde_json::json!({}));
    }

    /// Leaves image edit mode. With no unsaved changes it leaves at once; otherwise it asks whether to discard the
    /// changes, save them in a new file, or save them over the current picture.
    fn request_leave_image_edit(&self) {
        let imp = self.imp();
        if !imp.viewer.is_editing_image() {
            return;
        }
        if imp.viewer.cancel_edit_crop() {
            return;
        }
        if !imp.viewer.has_unsaved_image_changes() {
            imp.viewer.cancel_image_edit();
            return;
        }
        let dialog = adw::AlertDialog::new(Some("Save Changes?"), Some("This picture has unsaved changes."));
        adw::prelude::AlertDialogExt::add_response(&dialog, "cancel", "Cancel");
        adw::prelude::AlertDialogExt::add_response(&dialog, "discard", "Discard");
        adw::prelude::AlertDialogExt::set_response_appearance(&dialog, "discard", adw::ResponseAppearance::Destructive);
        adw::prelude::AlertDialogExt::add_response(&dialog, "save-as", "Save as");
        adw::prelude::AlertDialogExt::add_response(&dialog, "save", "Save");
        adw::prelude::AlertDialogExt::set_response_appearance(&dialog, "save", adw::ResponseAppearance::Suggested);
        adw::prelude::AlertDialogExt::set_default_response(&dialog, Some("cancel"));
        adw::prelude::AlertDialogExt::set_close_response(&dialog, "cancel");
        let weak = self.downgrade();
        adw::prelude::AlertDialogExt::connect_response(&dialog, None, move |_, response| {
            let Some(window) = weak.upgrade() else { return };
            let viewer = &window.imp().viewer;
            match response {
                "discard" => {
                    viewer.cancel_image_edit();
                }
                "save" => viewer.save_image_edit(),
                "save-as" => viewer.save_image_edit_as(),
                _ => {}
            }
        });
        adw::prelude::AdwDialogExt::present(&dialog, Some(self));
    }

    /// Shows the item selected in the browse view in the viewer, or returns from the viewer to the browse view. The
    /// viewer stays loaded while it is hidden, so the same picture or video is still there when the toggle comes back.
    /// The viewer goes back to where it last played from, so a playlist comes back even after the viewer was closed.
    fn toggle_viewer(&self) {
        let imp = self.imp();
        if imp.viewer_open.get() {
            if imp.viewer.is_editing_image() {
                self.request_leave_image_edit();
                return;
            }
            // Hide rather than close: the item stays loaded, a video pauses, and coming back does not reload it.
            imp.viewer.suspend();
            self.hide_viewer_page();
            return;
        }
        if imp.last_playback.get() == PlaybackSource::Playlist {
            let (order, current) = playlist::with(|list| (list.order().to_vec(), list.current_path().cloned()));
            if !order.is_empty() {
                if current.is_some_and(|current| imp.viewer.resident_path().as_ref() == Some(&current)) {
                    imp.playlist_playing.set(true);
                    self.apply_folder_end();
                    imp.viewer.update_paths(order);
                    self.show_viewer_page();
                    imp.viewer.resume();
                } else {
                    // The playlist moved on while the viewer was hidden, so the new item has to be loaded.
                    self.play_playlist();
                }
                return;
            }
            // An emptied playlist has nothing to come back to, so the selected item is shown instead.
        }
        imp.last_playback.set(PlaybackSource::Selection);
        let Some(browse) = self.active_browse() else { return };
        let Some(name) = browse.selected_name() else { return };
        let Some(folder) = self.current_path() else { return };
        let path = folder.join(name);
        if !browse.media_paths().iter().any(|listed| *listed == path) {
            return;
        }
        if imp.viewer.resident_path().as_ref() == Some(&path) {
            imp.viewer.update_paths(browse.media_paths());
            self.show_viewer_page();
            imp.viewer.resume();
        } else {
            // Browsing selected another item while the viewer was hidden, so that one is loaded.
            self.open_viewer(&browse, &path);
        }
    }

    /// Applies the settings the viewer shows its pictures and videos with, and the window title, which
    /// depends on one of them.
    fn apply_viewer_settings(&self, settings: &Settings) {
        let viewer = &self.imp().viewer;
        viewer.set_zoom_step(settings.int("image.zoom-step"));
        viewer.set_video_start_delay(settings.int("video.start-delay"));
        viewer.set_slideshow_delay(settings.int("viewer.slideshow-delay"));
        viewer.set_slideshow_shuffle(settings.boolean("viewer.slideshow-shuffle"));
        viewer.set_expand_limit(settings.int("image.expand-up-to-factor"));
        viewer.set_keep_fit(settings.boolean("image.keep-fit"));
        viewer.set_original_focus(OriginalFocus::from_name(&settings.string("image.original-focus")));
        viewer.set_minimum_zoom_unlocked(settings.boolean("image.unlock-minimum-zoom"));
        viewer.set_default_fit(Fit::from_name(&settings.string("image.fit")).unwrap_or_default());
        viewer.set_smooth_scrolling(settings.boolean("image.smooth-scrolling"));
        viewer.set_scaling(Scaling::from_name(&settings.string("image.scaling-filter")), settings.boolean("image.smooth-upscaling"));
        viewer.set_zoom_indicator(ZoomIndicator::from_name(&settings.string("image.zoom-indicator")).unwrap_or_default());
        viewer.set_auto_hide_cursor(settings.boolean("viewer.auto-hide-cursor"));
        viewer.set_blurred_background(settings.boolean("viewer.blurred-background"));
        viewer.set_status_bar(settings.boolean("viewer.status-bar.shown"));
        viewer.set_time_scaling(settings.boolean("video.scaled-times"));
        viewer.set_app_volume(settings.double("video.app-volume"));
        viewer.set_svp(crate::mpv::svp::Config::from_settings(settings));
        self.apply_folder_end();
        viewer.set_remember(super::media_viewer::Remember {
            enabled: settings.boolean("remember.enabled"),
            position: settings.boolean("remember.position"),
            speed: settings.boolean("remember.speed"),
            volume: settings.boolean("remember.volume"),
            aspect: settings.boolean("remember.aspect"),
            rotation: settings.boolean("remember.rotation"),
            zoom: settings.boolean("remember.zoom"),
            pan: settings.boolean("remember.pan"),
        });
        viewer.set_history(super::media_viewer::HistorySettings {
            enabled: settings.boolean("history.enabled"),
            images: settings.boolean("history.images"),
            image_seconds: settings.int("history.image-seconds"),
            videos: settings.boolean("history.videos"),
            video_seconds: settings.int("history.video-seconds"),
            video_percent: settings.int("history.video-percent"),
            count_paused: settings.boolean("history.count-paused"),
            heatmap: settings.boolean("history.heatmap"),
            heatmap_min_percent: settings.int("history.heatmap-min-percent"),
            heatmap_per_play: settings.int("history.heatmap-per-play"),
            show_stats: settings.boolean("history.show-stats"),
        });
        let crop_method = crate::mpv::framing::CropMethod::from_name(&settings.string("video.crop.method"));
        viewer.set_framing(crate::mpv::Framing {
            crop: settings.boolean("video.crop.enabled").then_some(crop_method),
            trim_pixels: settings.int("video.crop.trim"),
            aspect: crate::mpv::framing::aspect_from_name(&settings.string("video.crop.ratio")),
            backdrop: settings.boolean("video.backdrop.enabled").then(|| crate::mpv::framing::Backdrop {
                zoom: settings.double("video.backdrop.zoom"),
                blur: settings.int("video.backdrop.blur"),
                dim: settings.double("video.backdrop.dim"),
            }),
        });
        let (animated, millis) = (settings.boolean("window.sidebar.animations"), settings.int("window.sidebar.animation-ms").max(0) as u32);
        let imp = self.imp();
        for split in [(*imp.split).clone(), (*imp.playlist_split).clone(), viewer.playlist_split()] {
            split.set_animation(animated, millis);
        }
        viewer.set_bar_animation(animated, millis);
        imp.content_revealer.set_transition_duration(if animated { millis } else { 0 });
        viewer.set_controls_layout(super::media_viewer::ControlsLayout {
            locked: settings.boolean("video.controls.locked"),
            x: settings.double("video.controls.x"),
            y: settings.double("video.controls.y"),
            width: settings.double("video.controls.width"),
        });
        let layout = super::media_overlay::layout_from_settings(settings);
        self.messages().set_margins(&layout);
        self.messages().configure(layout.elements.iter().find(|element| element.kind == crate::overlay::Kind::Messages));
        viewer.set_overlay_layout(layout);
        self.update_title();
    }

    /// Tells the viewer what stepping past the ends does: what the setting says for a folder. In the playlist it stops,
    /// so a video that ends does not start the playlist over, and there is no next folder to go to.
    fn apply_folder_end(&self) {
        let Some(settings) = self.imp().settings.get() else { return };
        let end = if self.imp().playlist_playing.get() {
            FolderEnd::Stop
        } else {
            FolderEnd::from_name(&settings.string("viewer.folder-end"))
        };
        self.imp().viewer.set_folder_end(end);
    }

    /// Titles the window with the file name of the picture or video the viewer shows, followed by the app's
    /// name, when the setting that asks for it is on. Otherwise, and when the viewer is not open, it is
    /// titled by the app.
    fn update_title(&self) {
        let imp = self.imp();
        let info = imp.settings.get().is_some_and(|settings| settings.boolean("viewer.image-info-in-title"));
        let item = (info && imp.viewer_open.get()).then(|| imp.viewer.shown_item()).flatten();
        let title = match item {
            Some(item) => {
                let name = item.path.file_name().map_or_else(String::new, |name| name.to_string_lossy().into_owned());
                format!("{name} - rsimgv")
            }
            None => "rsimgv".to_owned(),
        };
        self.set_title(Some(&title));
    }

    /// The window's own actions that menus and the playlist panel run, and every catalogue action as a GIO action in the
    /// group its name starts with, so menus and buttons can name it: `cursor.move` is `move` in the `cursor` group. Each
    /// runs `perform`, which is also what a key binding runs, with the context the binding is in.
    fn add_binding_actions(&self) {
        let weak = self.downgrade();
        // The notification action takes what to show as its parameter: the message, the level and the seconds.
        let notify = gio::SimpleAction::new("notify", Some(&<(String, String, f64)>::static_variant_type()));
        notify.connect_activate({
            let weak = weak.clone();
            move |_, parameter| {
                let Some(window) = weak.upgrade() else { return };
                if let Some((message, level, seconds)) = parameter.and_then(|parameter| parameter.get::<(String, String, f64)>()) {
                    window.show_notification(&message, &level, seconds);
                }
            }
        });
        self.add_action(&notify);
        // Menu items contributed by plugins name this action and pass the full plugin action name.
        let plugin_action = gio::SimpleAction::new("plugin-action", Some(glib::VariantTy::STRING));
        plugin_action.connect_activate({
            let weak = weak.clone();
            move |_, parameter| {
                let Some(window) = weak.upgrade() else { return };
                if let Some(name) = parameter.and_then(|parameter| parameter.get::<String>()) {
                    crate::plugins::invoke_action(&name, &window);
                }
            }
        });
        self.add_action(&plugin_action);
        bound_action(self, &weak, "viewing-history", Window::show_viewing_history);
        // The playlist panel's buttons and menu items.
        bound_action(self, &weak, "playlist-play", Window::play_playlist);
        bound_action(self, &weak, "playlist-next", |window| window.step_playlist(true));
        bound_action(self, &weak, "playlist-previous", |window| window.step_playlist(false));
        bound_action(self, &weak, "playlist-load", Window::choose_playlist_to_load);
        bound_action(self, &weak, "playlist-save", Window::choose_playlist_to_save);
        bound_action(self, &weak, "playlist-clear", Window::confirm_clear_playlist);
        bound_action(self, &weak, "playlist-add-current", Window::add_current_to_playlist);
        bound_action(self, &weak, "playlist-add-files", Window::choose_files_to_add);
        bound_action(self, &weak, "playlist-add-directory", Window::choose_directory_to_add);
        bound_action(self, &weak, "playlist-remove-current", Window::remove_current_from_playlist);
        bound_action(self, &weak, "playlist-save-current", Window::save_playlist_current);
        bound_action(self, &weak, "playlist-load-url", Window::ask_playlist_url);
        bound_action(self, &weak, "playlist-pause", |window| window.imp().viewer.pause());

        let mut groups: Vec<(&'static str, gio::SimpleActionGroup)> = Vec::new();
        for action in ACTIONS {
            // The application has its own actions, the notification and script actions need what their bindings carry,
            // and the playlist's detach toggle is a stateful window action of its own.
            if matches!(action.name, NOTIFY_ACTION | SCRIPT_ACTION | "win.playlist-detach") {
                continue;
            }
            let Some((group, short)) = action.name.split_once('.') else { continue };
            if group == "app" {
                continue;
            }
            let signature = match (action.value, action.target) {
                (Some(_), Some(_)) => Some("(ds)"),
                (Some(_), None) => Some("md"),
                (None, Some(_)) => Some("s"),
                (None, None) => None,
            };
            let gio_action = gio::SimpleAction::new(short, signature.map(|signature| glib::VariantTy::new(signature).expect("a valid type")));
            let name = action.name;
            let weak = weak.clone();
            gio_action.connect_activate(move |_, parameter| {
                let Some(window) = weak.upgrade() else { return };
                let (value, target) = parameter.map_or((None, None), call_parameter);
                window.perform(name, Call { value, target: target.as_deref(), context: None });
            });
            if group == "win" {
                self.add_action(&gio_action);
                continue;
            }
            match groups.iter().find(|(prefix, _)| *prefix == group) {
                Some((_, map)) => map.add_action(&gio_action),
                None => {
                    let map = gio::SimpleActionGroup::new();
                    map.add_action(&gio_action);
                    groups.push((group, map));
                }
            }
        }
        for (prefix, map) in groups {
            self.insert_action_group(prefix, Some(&map));
        }
    }

    /// The context `action` acts in when it acts by context: the one its binding is in, or, for a Global binding or a
    /// caller that is not a binding, the deepest context active now that the action can act in, which is where the
    /// focus is if the action acts there. The viewer is the picture or the video it shows.
    fn acting_context(&self, action: &ActionInfo, bound: Option<Scope>) -> Scope {
        let context = match bound {
            Some(context) if context != Scope::Global => context,
            _ => self
                .active_scopes()
                .into_iter()
                .filter(|scope| action.contexts().contains(scope))
                .max_by_key(|scope| scope.depth())
                .unwrap_or(Scope::Global),
        };
        match context {
            Scope::View if self.imp().viewer.shows_video() => Scope::Video,
            Scope::View => Scope::Image,
            context => context,
        }
    }

    /// Runs the catalogue action `name` as `call` asks: with its value and target, or the action's defaults, on what
    /// its context holds. Returns whether there is such an action to run. The notification and script actions are run
    /// by their callers, who have what their bindings carry.
    pub fn perform(&self, name: &str, call: Call) -> bool {
        let Some(action) = find_action(name) else { return false };
        if name.starts_with("plugin.") {
            return crate::plugins::invoke_action(name, self);
        }
        let value = call.value.or(action.value.map(|info| info.default)).unwrap_or_default();
        let target = action.target.map_or("", |info| info.name(call.target));
        let context = self.acting_context(action, call.context);
        let imp = self.imp();
        let viewer = &imp.viewer;
        match name {
            "app.quit" => {
                let _ = WidgetExt::activate_action(self, "app.quit", None);
            }
            "win.settings" | "win.settings-option" => {
                let unspecified = name == "win.settings" && call.target.is_none();
                self.present_preferences(if unspecified { None } else { Some(target) })
            }
            "win.toggle-fullscreen" => {
                if self.is_fullscreen() {
                    self.unfullscreen();
                } else {
                    self.fullscreen();
                }
            }
            "win.toggle-sidebar" => imp.split.set_show_sidebar(!imp.split.show_sidebar()),
            "win.toggle-bookmarks" => imp.bookmarks_expander.set_expanded(!imp.bookmarks_expander.is_expanded()),
            "win.toggle-filesystem" => imp.filesystem_expander.set_expanded(!imp.filesystem_expander.is_expanded()),
            "win.toggle-playlist" => self.toggle_playlist_panel(),
            "win.playlist-detach" => self.toggle_detached_playlist(),
            "win.toggle-viewer" => self.toggle_viewer(),
            "win.present" => self.present(),
            "win.focus" => match target {
                "previous" => self.cycle_focus(true),
                "tree" => self.focus_pane(FocusPane::Tree),
                "content" => self.focus_pane(FocusPane::Content),
                "playlist" => self.focus_pane(FocusPane::Playlist),
                _ => self.cycle_focus(false),
            },
            "win.toggle-keybinds" => self.toggle_keybinds_overlay(),
            "nav.back" => imp.navigation.back(),
            "nav.forward" => imp.navigation.forward(),
            "nav.up" => self.go_up(),
            // In the viewer, the folder steps go to the next folder with media, and show its first item.
            "nav.folder" => {
                let forward = !target.starts_with("previous");
                if target.ends_with("media") || self.viewer_is_open() {
                    self.step_media_folder_later(forward);
                } else {
                    self.step_folder_later(forward);
                }
            }
            "nav.open-folder" => self.open_folder(),
            "nav.edit-location" => self.edit_location(),
            "nav.bookmark" => self.bookmark_current_folder(),
            // Plain moves mark only the item the cursor lands on. Keeping moves keep the marks, and extending ones mark
            // every item from the anchor to where it lands.
            "cursor.move" => self.move_list_cursor(context, target, CursorMove::Replace),
            "cursor.move-keeping" => self.move_list_cursor(context, target, CursorMove::Keep),
            "cursor.extend" => self.move_list_cursor(context, target, CursorMove::Extend),
            "cursor.toggle-mark" => self.with_browse(BrowseView::toggle_mark_at_cursor),
            "cursor.select-all" => match context {
                Scope::Playlist => self.with_playlist(PlaylistPanel::select_all),
                _ => self.with_browse(BrowseView::select_all),
            },
            "cursor.activate" => match context {
                Scope::Playlist => {
                    if target == "from-start" {
                        viewer.set_ignore_saved_position(true);
                    }
                    self.with_playlist(|panel| panel.run_selection_action("play"))
                }
                Scope::Tree => imp.tree.toggle_selected(),
                _ => {
                    if target == "from-start" {
                        viewer.set_ignore_saved_position(true);
                    }
                    self.with_browse(BrowseView::activate_selected)
                }
            },
            "browse.properties" => self.show_properties(self.properties_targets()),
            "browse.show-tooltip" => self.with_browse(BrowseView::show_tooltip_now),
            "browse.toggle-hidden" => self.toggle_setting("browse.show-hidden"),
            "browse.toggle-media-only" => self.toggle_setting("browse.media-only"),
            "browse.toggle-favourites-only" => self.toggle_setting("browse.favourites-only"),
            "browse.toggle-filename" => self.toggle_filename(),
            "browse.toggle-remote-titles" => self.toggle_remote_titles(),
            "browse.toggle-item-info" => self.toggle_item_info(),
            "search.toggle" => match context {
                Scope::Playlist => self.with_playlist(PlaylistPanel::toggle_search),
                _ => self.toggle_browse_search(),
            },
            "search.focus" => match context {
                Scope::Playlist => self.with_playlist(PlaylistPanel::focus_search),
                _ => self.focus_browse_search(),
            },
            "zoom.in" => self.zoom_context(context, true, target == "pointer"),
            "zoom.out" => self.zoom_context(context, false, target == "pointer"),
            "zoom.reset" => match context {
                Scope::Browse => self.reset_item_size(),
                Scope::Image => viewer.reset_zoom(),
                Scope::Video => viewer.reset_video_zoom(),
                _ => {}
            },
            "view.step" => {
                if viewer.is_editing_image() {
                    self.request_leave_image_edit();
                } else {
                    match target {
                        "previous" => viewer.step(false),
                        "first" => viewer.jump(false),
                        "last" => viewer.jump(true),
                        _ => viewer.step(true),
                    }
                }
            }
            "view.close" => self.close_viewer(),
            "view.pin" => viewer.toggle_pinned(),
            "view.toggle-thumbnail-bar" => self.toggle_setting("viewer.thumbnail-bar.shown"),
            "view.toggle-thumbnail-bar-pin" => self.toggle_setting("viewer.thumbnail-bar.pinned"),
            "view.toggle-thumbnail-bar-overlay" => self.toggle_setting("viewer.thumbnail-bar.overlay"),
            "view.toggle-status-bar" => self.toggle_setting("viewer.status-bar.shown"),
            "view.save-screenshot" => self.save_screenshot(),
            "view.copy-screenshot" => self.copy_screenshot(),
            "view.open-screenshot" => self.open_screenshot_in_new_tab(),
            "view.toggle-slideshow" => viewer.toggle_auto_advance(),
            "view.toggle-slideshow-shuffle" => self.toggle_slideshow_shuffle(),
            "view.rotate" => {
                let quarters = (value / 90.0).round() as i32;
                if viewer.is_editing_image() {
                    viewer.edit_rotate_by(quarters);
                } else {
                    viewer.reorient(move |orientation| (0..quarters.rem_euclid(4)).fold(orientation, |turned, _| turned.rotated_clockwise()));
                }
            }
            "view.set-rotation" => {
                if viewer.is_editing_image() {
                    viewer.edit_rotate_by((value / 90.0).round() as i32);
                } else {
                    viewer.reorient(|orientation| orientation.with_rotation(value));
                }
            }
            "view.flip" if target == "vertical" => {
                if viewer.is_editing_image() {
                    viewer.edit_flip(false);
                } else {
                    viewer.reorient(Orientation::flipped_vertically);
                }
            }
            "view.flip" => {
                if viewer.is_editing_image() {
                    viewer.edit_flip(true);
                } else {
                    viewer.reorient(Orientation::flipped_horizontally);
                }
            }
            "view.pan" => {
                let (dx, dy) = match target {
                    "down" => (0.0, 1.0),
                    "left" => (-1.0, 0.0),
                    "right" => (1.0, 0.0),
                    _ => (0.0, -1.0),
                };
                match context {
                    Scope::Video => viewer.pan_video(dx, dy),
                    _ => viewer.pan(dx * PAN_STEP, dy * PAN_STEP),
                }
            }
            "image.fit" => viewer.set_fit(match target {
                "width" => Fit::Width,
                "height" => Fit::Height,
                "fill" => Fit::Fill,
                "original" => Fit::Original,
                _ => Fit::Window,
            }),
            "image.fit-cycle" => viewer.cycle_fit(),
            "image.toggle-upscaled" => self.toggle_upscaled(),
            "image.compare-upscaled" => self.compare_upscaled(),
            "image.edit" => {
                if viewer.is_editing_image() {
                    self.request_leave_image_edit();
                } else {
                    viewer.begin_image_edit();
                }
            }
            "image.edit-rotate" => viewer.edit_rotate(target != "counterclockwise"),
            "image.edit-flip" => viewer.edit_flip(target != "vertical"),
            "image.edit-crop" => {
                if viewer.is_cropping_image() {
                    viewer.cancel_edit_crop();
                } else {
                    viewer.start_edit_crop();
                }
            }
            "image.edit-resize" => viewer.open_resize_dialog(),
            "image.edit-undo" => viewer.edit_undo(),
            "image.edit-redo" => viewer.edit_redo(),
            "image.edit-save" => viewer.save_image_edit(),
            "image.edit-save-as" => viewer.save_image_edit_as(),
            "image.edit-cancel" => self.request_leave_image_edit(),
            "video.play-pause" => viewer.toggle_playback(),
            "video.reload" => viewer.reload_video(),
            "video.seek" => viewer.seek((value * 1_000_000.0) as i64),
            "video.chapter" => viewer.seek_chapter(target == "next"),
            "video.frame-seek" => viewer.frame_seek(value.round() as i64),
            "video.set-speed" => viewer.set_speed(value),
            "video.adjust-speed" => viewer.adjust_speed(value / 100.0),
            "video.volume" => self.adjust_volume(value / 100.0, VolumeTarget::from_name(target).unwrap_or_default()),
            "video.mute" => viewer.toggle_mute(),
            "video.repeat" => viewer.toggle_repeat(),
            "video.toggle-svp" => self.toggle_setting("video.svp.enabled"),
            "video.toggle-backdrop" => self.toggle_setting("video.backdrop.enabled"),
            "video.toggle-crop" => self.toggle_crop(),
            "video.cycle-crop-ratio" => self.cycle_crop_ratio(target),
            "video.edit-crop" => viewer.toggle_manual_crop(),
            "video.lock-crop" => viewer.toggle_crop_lock(),
            "video.set-aspect" => self.set_video_aspect(target),
            "video.cycle-aspect" => self.cycle_video_aspect(target),
            "video.timeline-set" => viewer.timeline_set(),
            "video.timeline-remove" => viewer.timeline_remove(),
            "video.timeline-clear" => viewer.timeline_clear(),
            "video.timeline-step" => viewer.timeline_seek(target == "next"),
            "video.set-thumbnail-frame" => viewer.set_thumbnail_frame(),
            "item.toggle-favourite" => self.toggle_favourite(),
            "item.edit-tags" => self.edit_tags(),
            "item.edit-performers" => self.edit_performers(),
            "item.edit-properties" => self.edit_properties(),
            "item.rate" => {
                viewer.set_rating(target.parse::<u8>().ok().filter(|stars| (1..=5).contains(stars)).map(|stars| stars * 20));
                self.refresh_favourites();
            }
            "playlist.toggle" => self.toggle_in_playlist(),
            "playlist.play" => self.play_playlist(),
            "playlist.step" => match target {
                "previous" => self.step_playlist(false),
                "first" => self.jump_playlist(false),
                "last" => self.jump_playlist(true),
                _ => self.step_playlist(true),
            },
            "playlist.load" => self.choose_playlist_to_load(),
            "playlist.save" => self.choose_playlist_to_save(),
            "playlist.clear" => self.confirm_clear_playlist(),
            "playlist.shuffle" => self.toggle_playlist_shuffle(),
            "cache.clear-thumbnails" => self.confirm_clear_cache(Cache::Thumbnails, None),
            "cache.clear-frames" => self.confirm_clear_cache(Cache::Frames, None),
            "cache.clear-durations" => self.confirm_clear_cache(Cache::Durations, None),
            "cache.clear-copies" => self.confirm_clear_cache(Cache::Copies, None),
            "cache.clear-all" => self.confirm_clear_cache(Cache::All, None),
            "playlist.move" => {
                let moved = match target {
                    "down" => "move-down",
                    "top" => "move-top",
                    "bottom" => "move-bottom",
                    _ => "move-up",
                };
                self.with_playlist(|panel| panel.run_selection_action(moved));
            }
            "playlist.remove-selected" => self.with_playlist(|panel| panel.run_selection_action("remove-selected")),
            "tree.expand" => imp.tree.set_selected_expanded(true),
            "tree.collapse" => imp.tree.set_selected_expanded(false),
            _ => return false,
        }
        true
    }

    /// Moves the cursor of the list `context` names in `direction`, one of `CURSOR_DIRECTIONS`: the browse view's, as
    /// `mode` says, or the selection of the playlist, which extends with `CursorMove::Extend`, or of the folder tree. The
    /// playlist and the tree have no left or right, and a page there is `LIST_PAGE` rows.
    fn move_list_cursor(&self, context: Scope, direction: &str, mode: CursorMove) {
        let rows = match direction {
            "up" => -1,
            "down" => 1,
            "page-up" => -LIST_PAGE,
            "page-down" => LIST_PAGE,
            "first" => -i32::MAX,
            "last" => i32::MAX,
            _ => 0,
        };
        match context {
            Scope::Playlist if rows != 0 => self.with_playlist(|panel| {
                if mode == CursorMove::Extend {
                    panel.extend_selection(rows);
                } else {
                    panel.select_step(rows);
                }
            }),
            Scope::Tree if rows != 0 => self.imp().tree.move_selection(rows),
            Scope::Playlist | Scope::Tree => {}
            _ => self.with_browse(|view| match direction {
                "up" => view.move_cursor_y(-1, mode),
                "down" => view.move_cursor_y(1, mode),
                "left" => view.move_cursor_x(-1, mode),
                "right" => view.move_cursor_x(1, mode),
                "page-up" => view.move_cursor_page(-1, mode),
                "page-down" => view.move_cursor_page(1, mode),
                "first" if mode == CursorMove::Replace => view.select_first(),
                "last" if mode == CursorMove::Replace => view.select_last(),
                _ => view.move_cursor_x(rows, mode),
            }),
        }
    }

    /// Zooms what `context` shows in or out: the picture, keeping the point under the pointer in place if `at_pointer`,
    /// the video, or the browse view's items.
    fn zoom_context(&self, context: Scope, zoom_in: bool, at_pointer: bool) {
        let viewer = &self.imp().viewer;
        match (context, zoom_in, at_pointer) {
            (Scope::Browse, _, _) => self.resize_items(if zoom_in { THUMBNAIL_STEP } else { -THUMBNAIL_STEP }),
            (Scope::Video, _, _) => viewer.zoom_video(if zoom_in { ZOOM_STEP } else { 1.0 / ZOOM_STEP }),
            (Scope::Image, true, true) => viewer.zoom_in_at_pointer(),
            (Scope::Image, true, false) => viewer.zoom_in(),
            (Scope::Image, false, true) => viewer.zoom_out_at_pointer(),
            (Scope::Image, false, false) => viewer.zoom_out(),
            _ => {}
        }
    }

    /// Marks the context that holds the focus as the active one: a gradient stays along the bottom of it, and it
    /// pulses when the context changes.
    fn update_context_highlights(&self) {
        let imp = self.imp();
        let viewer = self.viewer_is_open();
        let browse = self.active_browse();
        let previous = imp.active_context.get();
        if self.focus_is_within(&*imp.tree) {
            imp.active_context.set(Some(FocusPane::Tree));
        } else if imp.playlist_panel.get().is_some_and(PlaylistPanel::has_focus) {
            imp.active_context.set(Some(FocusPane::Playlist));
        } else if self.focus_is_within(&*imp.viewer) || browse.as_ref().is_some_and(|browse| self.focus_is_within(browse)) {
            imp.active_context.set(Some(FocusPane::Content));
        }
        let active = imp.active_context.get();
        // The media player frame covers the sidebars, so none is marked while it is open.
        let tree = active == Some(FocusPane::Tree) && !viewer && imp.split.show_sidebar();
        let playlist = active == Some(FocusPane::Playlist)
            && !viewer
            && (imp.playlist_window.borrow().is_some() || self.active_playlist_split().show_sidebar());
        imp.split.set_sidebar_active(tree);
        imp.playlist_split.set_sidebar_active(playlist);
        imp.viewer.playlist_split().set_sidebar_active(false);
        // The content is marked on the viewer while it is open, else on the selected tab's browse view.
        let content = active == Some(FocusPane::Content);
        mark_active(imp.viewer.upcast_ref(), content && viewer);
        for position in 0..imp.tab_view.n_pages() {
            let page = imp.tab_view.nth_page(position);
            let selected = browse.as_ref().is_some_and(|browse| *browse.upcast_ref::<gtk::Widget>() == page.child());
            mark_active(&page.child(), content && !viewer && selected);
        }
        let holder = self.context_widget(active).and_then(|widget| active_holder(&widget));
        let before = imp.line_target.borrow().as_ref().and_then(|target| target.upgrade());
        // The media frame does not keep the line: it only flashes when the frame is activated.
        if let Some(line) = imp.context_line.get() {
            let media = holder.as_ref().is_some_and(|holder| *holder == *imp.viewer.upcast_ref::<gtk::Widget>());
            if media {
                line.add_css_class("flash-only");
            } else {
                line.remove_css_class("flash-only");
            }
        }
        let moved = holder.is_some() && before != holder;
        *imp.line_target.borrow_mut() = holder.map(|holder| holder.downgrade());
        if moved && previous.is_some() {
            self.pulse_line();
        }
    }

    /// Puts the accent line over the content, as a layer above the window's pages so nothing in the pane covers it.
    fn setup_context_line(&self) {
        let imp = self.imp();
        let line = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        line.add_css_class("context-line");
        line.set_halign(gtk::Align::Start);
        line.set_valign(gtk::Align::Start);
        line.set_can_target(false);
        line.set_focusable(false);
        line.set_visible(false);
        imp.message_layer.add_overlay(&line);
        let _ = imp.context_line.set(line);
        let weak = self.downgrade();
        imp.message_layer.add_tick_callback(move |_, _| {
            if let Some(window) = weak.upgrade() {
                window.place_context_line();
            }
            glib::ControlFlow::Continue
        });
    }

    /// Lays the accent line along the bottom of the pane it marks, following the pane as it moves and resizes.
    fn place_context_line(&self) {
        let imp = self.imp();
        let Some(line) = imp.context_line.get() else { return };
        let target = imp.line_target.borrow().as_ref().and_then(|target| target.upgrade());
        let bounds = target.filter(|target| target.is_mapped()).and_then(|target| target.compute_bounds(&*imp.message_layer));
        match bounds {
            Some(bounds) if bounds.width() >= 1.0 => {
                let bottom = (bounds.y() + bounds.height()).round() as i32;
                line.set_margin_start(bounds.x().round() as i32);
                line.set_margin_top((bottom - CONTEXT_LINE_HEIGHT).max(0));
                line.set_width_request(bounds.width().round() as i32);
                line.set_height_request(CONTEXT_LINE_HEIGHT);
                line.set_visible(true);
            }
            _ => line.set_visible(false),
        }
    }

    /// Flashes the accent line brighter for a moment, which the style sheet fades back.
    fn pulse_line(&self) {
        let Some(line) = self.imp().context_line.get() else { return };
        line.remove_css_class("focus-pulse");
        line.add_css_class("focus-pulse");
        let line = line.downgrade();
        glib::timeout_add_local_once(FOCUS_PULSE, move || {
            if let Some(line) = line.upgrade() {
                line.remove_css_class("focus-pulse");
            }
        });
    }

    /// The widget the pulse for `pane` outlines.
    fn context_widget(&self, pane: Option<FocusPane>) -> Option<gtk::Widget> {
        let imp = self.imp();
        match pane? {
            FocusPane::Tree if !self.viewer_is_open() && imp.split.show_sidebar() => Some(imp.tree.clone().upcast()),
            FocusPane::Tree => None,
            FocusPane::Playlist => imp.playlist_panel.get().map(|panel| panel.content().clone().upcast()),
            FocusPane::Content if self.viewer_is_open() => Some(imp.viewer.clone().upcast()),
            FocusPane::Content => self.active_browse().map(|browse| browse.upcast()),
        }
    }

    /// Where the keyboard focus is: in the folder tree, in the playlist, or else in the content, the browse view or the
    /// viewer.
    fn focused_pane(&self) -> FocusPane {
        let imp = self.imp();
        if self.focus_is_within(&*imp.tree) {
            FocusPane::Tree
        } else if imp.playlist_panel.get().is_some_and(PlaylistPanel::has_focus) {
            FocusPane::Playlist
        } else {
            FocusPane::Content
        }
    }

    /// Whether the keyboard focus is in `widget` or one of its descendants.
    fn focus_is_within(&self, widget: &impl IsA<gtk::Widget>) -> bool {
        gtk::prelude::GtkWindowExt::focus(self).is_some_and(|focus| focus == *widget.upcast_ref::<gtk::Widget>() || focus.is_ancestor(widget))
    }

    /// Whether `pane` is on screen, so cycling the focus can land on it.
    fn pane_shown(&self, pane: FocusPane) -> bool {
        let imp = self.imp();
        match pane {
            // The folder tree lives in the split the viewer covers, so it is not a visible context then.
            FocusPane::Tree => !self.viewer_is_open() && imp.split.show_sidebar(),
            FocusPane::Content => true,
            FocusPane::Playlist => imp.playlist_window.borrow().is_some() || self.active_playlist_split().show_sidebar(),
        }
    }

    /// Moves the focus to the next pane that is shown: the folder tree, the content, then the playlist. Backwards, it
    /// goes the other way round.
    fn cycle_focus(&self, reverse: bool) {
        const ORDER: [FocusPane; 3] = [FocusPane::Tree, FocusPane::Content, FocusPane::Playlist];
        let current = self.focused_pane();
        let start = ORDER.iter().position(|pane| *pane == current).unwrap_or(1);
        let len = ORDER.len();
        let next = (1..=len).map(|step| ORDER[(start + if reverse { len - step } else { step }) % len]).find(|pane| self.pane_shown(*pane));
        self.focus_pane(next.unwrap_or(FocusPane::Content));
    }

    /// Moves the focus to `pane`, showing it first if it is hidden, then pulses it for a moment and names it over the
    /// window.
    fn focus_pane(&self, pane: FocusPane) {
        let imp = self.imp();
        let name = match pane {
            FocusPane::Tree => {
                self.set_show_sidebar(true);
                "Folder Tree"
            }
            FocusPane::Playlist => {
                if imp.playlist_panel.get().is_none() {
                    return;
                }
                let detached = imp.playlist_window.borrow().clone();
                match detached {
                    Some(detached) => gtk::prelude::GtkWindowExt::present(&detached),
                    None => self.active_playlist_split().set_show_sidebar(true),
                }
                "Playlist"
            }
            FocusPane::Content if self.viewer_is_open() => "Viewer",
            FocusPane::Content if self.active_browse().is_some() => "Browser",
            FocusPane::Content => return,
        };
        // A pane that was hidden may not be on screen yet, so the focus is tried again once it is.
        if !self.give_focus(pane) {
            let weak = self.downgrade();
            glib::idle_add_local_once(move || {
                if let Some(window) = weak.upgrade() {
                    window.give_focus(pane);
                }
            });
        }
        self.pulse_line();
        self.messages().show(Message::notification(format!("Focus: {name}")).level(Level::Info).lasting(FOCUS_NOTICE));
    }

    /// Asks `pane` to take the keyboard focus. Returns whether it did.
    fn give_focus(&self, pane: FocusPane) -> bool {
        let imp = self.imp();
        match pane {
            FocusPane::Tree => imp.tree.focus_list(),
            FocusPane::Playlist => imp.playlist_panel.get().is_some_and(PlaylistPanel::focus_list),
            FocusPane::Content if self.viewer_is_open() => imp.viewer.grab_focus(),
            FocusPane::Content => self.active_browse().is_some_and(|browse| browse.focus_grid()),
        }
    }

    /// Runs `f` on the playlist panel.
    fn with_playlist(&self, f: impl FnOnce(&PlaylistPanel)) {
        if let Some(panel) = self.imp().playlist_panel.get() {
            f(panel);
        }
    }

    /// The actions behind the playlist's menu items and its panel, which say what they work on in their parameter.
    fn add_playlist_actions(&self, settings: &Settings) {
        let weak = self.downgrade();
        // The menu's column toggles are window actions, so they work from any part of the window.
        for (key, action, _, _, _) in crate::ui::playlist_panel::COLUMNS {
            let (toggle, guard) = settings.create_toggle_action(key, action);
            self.add_action(&toggle);
            self.imp().action_guards.borrow_mut().push(guard);
        }
        let (repeat, guard) = settings.create_toggle_action("playlist.repeat", "playlist-repeat");
        self.add_action(&repeat);
        self.imp().action_guards.borrow_mut().push(guard);
        for name in ["playlist-add-paths", "playlist-remove-paths"] {
            let action = gio::SimpleAction::new(name, Some(&<Vec<String>>::static_variant_type()));
            let weak = weak.clone();
            action.connect_activate(move |_, parameter| {
                let (Some(window), Some(paths)) = (weak.upgrade(), parameter.and_then(|p| p.get::<Vec<String>>())) else { return };
                let paths: Vec<Location> = paths.into_iter().map(|text| Location::from_stored(&text)).collect();
                match name {
                    "playlist-add-paths" => window.add_to_playlist_later(paths, false),
                    _ => window.remove_from_playlist(&paths),
                }
            });
            self.add_action(&action);
        }
        for name in ["playlist-play-index", "playlist-remove-index"] {
            let action = gio::SimpleAction::new(name, Some(glib::VariantTy::UINT32));
            let weak = weak.clone();
            action.connect_activate(move |_, parameter| {
                let (Some(window), Some(index)) = (weak.upgrade(), parameter.and_then(|p| p.get::<u32>())) else { return };
                match name {
                    "playlist-play-index" => window.play_playlist_at(index as usize),
                    _ => {
                        if playlist::with(|list| list.remove_at(index as usize)) {
                            window.playlist_changed();
                        }
                    }
                }
            });
            self.add_action(&action);
        }
        // The state is the column the playlist was last sorted by, and whether it was sorted descending. An empty name is no sort.
        let sort_type = <(String, bool)>::static_variant_type();
        let saved_sort: (String, bool) = settings.value("playlist.sort").get().unwrap_or_default();
        let sort = gio::SimpleAction::new_stateful("playlist-sort", Some(&sort_type), &saved_sort.to_variant());
        let weak_sort = weak.clone();
        let settings_sort = settings.clone();
        sort.connect_activate(move |action, parameter| {
            let (Some(window), Some((column, descending))) = (weak_sort.upgrade(), parameter.and_then(|p| p.get::<(String, bool)>())) else { return };
            if let Some(sort) = SortColumn::from_name(&column) {
                window.sort_playlist(sort, descending);
                let state = (column, descending).to_variant();
                action.set_state(&state);
                let _ = settings_sort.set_value("playlist.sort", &state);
            }
        });
        self.add_action(&sort);
        // A check mark shows while the playlist is in its own window, which the main menu's item toggles.
        let detach = gio::SimpleAction::new_stateful("playlist-detach", None, &false.to_variant());
        let weak_detach = weak.clone();
        detach.connect_activate(move |_, _| {
            if let Some(window) = weak_detach.upgrade() {
                window.toggle_detached_playlist();
            }
        });
        self.add_action(&detach);
        let shuffle = gio::SimpleAction::new_stateful("playlist-shuffle", None, &playlist::with(|list| list.is_shuffled()).to_variant());
        let weak_shuffle = weak.clone();
        shuffle.connect_activate(move |_, _| {
            if let Some(window) = weak_shuffle.upgrade() {
                window.toggle_playlist_shuffle();
            }
        });
        self.add_action(&shuffle);
        let edit = gio::SimpleAction::new("playlist-edit-title", Some(glib::VariantTy::UINT32));
        let weak_edit = weak.clone();
        edit.connect_activate(move |_, parameter| {
            let (Some(window), Some(index)) = (weak_edit.upgrade(), parameter.and_then(|p| p.get::<u32>())) else { return };
            window.edit_playlist_title(index as usize);
        });
        self.add_action(&edit);
        let delete = gio::SimpleAction::new("playlist-delete", Some(glib::VariantTy::STRING));
        let weak_delete = weak.clone();
        delete.connect_activate(move |_, parameter| {
            let (Some(window), Some(path)) = (weak_delete.upgrade(), parameter.and_then(|p| p.get::<String>())) else { return };
            window.confirm_delete_from_disk(Location::from_stored(&path));
        });
        self.add_action(&delete);
        let reveal = gio::SimpleAction::new("reveal-path", Some(glib::VariantTy::STRING));
        let weak_reveal = weak.clone();
        reveal.connect_activate(move |_, parameter| {
            let (Some(window), Some(path)) = (weak_reveal.upgrade(), parameter.and_then(|p| p.get::<String>())) else { return };
            window.reveal_path(&Location::from_stored(&path));
        });
        self.add_action(&reveal);
        let open_with = gio::SimpleAction::new("playlist-open-with", Some(&<(String, String)>::static_variant_type()));
        let weak_open = weak.clone();
        open_with.connect_activate(move |_, parameter| {
            let (Some(window), Some((script, path))) = (weak_open.upgrade(), parameter.and_then(|p| p.get::<(String, String)>())) else { return };
            window.run_script_on(&script, Some(Location::from_stored(&path)));
        });
        self.add_action(&open_with);
        // The items at the positions given move together, one place `up` or `down`, or to the `start` or the `end`.
        let group = gio::SimpleAction::new("playlist-move-items", Some(&<(Vec<u32>, String)>::static_variant_type()));
        group.connect_activate({
            let weak = weak.clone();
            move |_, parameter| {
                let Some(window) = weak.upgrade() else { return };
                let Some((indices, shift)) = parameter.and_then(|p| p.get::<(Vec<u32>, String)>()) else { return };
                let Some(shift) = playlist::Shift::from_name(&shift) else { return };
                let indices: Vec<usize> = indices.into_iter().map(|index| index as usize).collect();
                if playlist::with(|list| list.move_items(&indices, shift)) {
                    window.playlist_changed();
                }
            }
        });
        self.add_action(&group);
        let moved = gio::SimpleAction::new("playlist-move", Some(&<(u32, u32)>::static_variant_type()));
        moved.connect_activate(move |_, parameter| {
            let (Some(window), Some((from, to))) = (weak.upgrade(), parameter.and_then(|p| p.get::<(u32, u32)>())) else { return };
            crate::debug_log!("playlist-debug: move {from} -> {to}");
            if playlist::with(|list| list.move_item(from as usize, to as usize)) {
                window.playlist_changed();
            }
        });
        self.add_action(&moved);
    }

    /// The items a key adds to or removes from the playlist: the one the viewer shows or, while browsing, the marked
    /// ones or else the one under the cursor.
    fn playlist_targets(&self) -> Vec<Location> {
        if !self.viewer_is_open() {
            let marked = self.active_browse().map(|browse| browse.marked_paths()).unwrap_or_default();
            if !marked.is_empty() {
                return marked;
            }
        }
        self.script_target().into_iter().collect()
    }

    /// Opens the tag editor for the item in front of the user: the one the viewer shows, or else the one under
    /// the browse cursor, where its filesystem can change tags.
    fn edit_tags(&self) {
        let Some(path) = self.viewer_item().map(|item| item.path).or_else(|| self.script_target()) else {
            self.notify("Nothing is selected to tag");
            return;
        };
        let path = vfs::favourite_target(&path);
        if crate::fs::known_dir(&path) == Some(true) {
            self.notify("Folders have no tags to change");
            return;
        }
        if !vfs::tags_editable(&path) {
            self.notify_error("This item's tags cannot be changed");
            return;
        }
        super::tag_editor::present(self, path);
    }

    /// Opens the performer editor for the item in front of the user, as `edit_tags` is for tags.
    fn edit_performers(&self) {
        let Some(path) = self.viewer_item().map(|item| item.path).or_else(|| self.script_target()) else {
            self.notify("Nothing is selected to change performers");
            return;
        };
        let path = vfs::favourite_target(&path);
        if crate::fs::known_dir(&path) == Some(true) {
            self.notify("Folders have no performers to change");
            return;
        }
        if !vfs::performers_editable(&path) {
            self.notify_error("This item's performers cannot be changed");
            return;
        }
        super::performer_editor::present(self, path);
    }

    /// Opens the property editor for the item in front of the user, as `edit_tags` is for tags.
    fn edit_properties(&self) {
        let Some(path) = self.viewer_item().map(|item| item.path).or_else(|| self.script_target()) else {
            self.notify("Nothing is selected to change properties");
            return;
        };
        let path = vfs::favourite_target(&path);
        if crate::fs::known_dir(&path) == Some(true) {
            self.notify("Folders have no properties to change");
            return;
        }
        if !vfs::properties_editable(&path) {
            self.notify_error("This item's properties cannot be changed here");
            return;
        }
        super::property_editor::present(self, path);
    }

    /// Shows these properties for the item at `location` everywhere they are shown, as they were just
    /// changed: a changed title at once in the browse view, the playlist and the thumbnail bar.
    pub fn properties_changed(&self, location: &Location, changed: &[(String, String)]) {
        if let Some((_, title)) = changed.iter().find(|(key, _)| key == "title") {
            let title = { let title = title.trim().to_owned(); (!title.is_empty()).then_some(title) };
            vfs::set_cached_remote_title(location, title.clone());
            if let Some(store) = crate::storage::remote_info::RemoteInfo::shared() {
                store.set_title(location, title.as_deref());
            }
            // What is kept of the file is brought up to date from the server in the background, so the
            // title just changed and the rest of what it says agree there.
            let path = location.clone();
            glib::spawn_future_local(async move {
                let _ = vfs::enrich(&path).await;
            });
            if let Some(entry) = crate::fs::FileStore::shared().peek(location) {
                entry.set_title(title.clone());
            }
            for window in self.app_windows() {
                for page in window.imp().tab_view.pages().iter::<adw::TabPage>().flatten() {
                    if let Ok(browse) = page.child().downcast::<BrowseView>() {
                        browse.set_entry_title(location, title.clone());
                    }
                }
                window.imp().viewer.thumbnail_bar().refresh();
                if let Some(panel) = window.imp().playlist_panel.get() {
                    panel.refresh();
                }
            }
        }
        for window in self.app_windows() {
            window.imp().viewer.refresh_item_status();
        }
    }

    /// Shows these performers for the item at `location` everywhere they are shown, as they were just changed.
    pub fn performers_changed(&self, location: &Location, performers: Vec<String>) {
        for window in self.app_windows() {
            window.imp().viewer.refresh_item_status();
            for page in window.imp().tab_view.pages().iter::<adw::TabPage>().flatten() {
                if let Ok(browse) = page.child().downcast::<BrowseView>() {
                    browse.set_entry_performers(location, performers.clone());
                }
            }
        }
    }

    /// Shows these tags for the item at `location` everywhere they are shown, as they were just changed.
    pub fn tags_changed(&self, location: &Location, tags: Vec<String>) {
        for window in self.app_windows() {
            window.imp().viewer.refresh_item_status();
            for page in window.imp().tab_view.pages().iter::<adw::TabPage>().flatten() {
                if let Ok(browse) = page.child().downcast::<BrowseView>() {
                    browse.set_entry_tags(location, tags.clone());
                }
            }
        }
    }

    /// Makes the item in front of the user a favourite, or takes it back: the one the viewer shows, or else the one
    /// under the browse cursor, if it is a file.
    fn toggle_favourite(&self) {
        let imp = self.imp();
        if self.viewer_is_open() {
            imp.viewer.toggle_favourite();
            return;
        }
        let Some(browse) = self.active_browse() else { return };
        let Some(path) = self.script_target() else { return };
        if browse.selected_is_dir() {
            self.notify("Only pictures and videos can be favourites");
            return;
        }
        let Some(favourites) = Favourites::shared() else {
            self.notify_error("The favourites are unavailable");
            return;
        };
        let favourite = !favourites.contains(&path).unwrap_or(false);
        if let Err(err) = favourites.set(&path, favourite) {
            self.notify_error(&format!("Could not save the favourite: {err}"));
            return;
        }
        crate::services::remote::favourite_changed(&path, favourite);
        self.notify(if favourite { "Added to favourites" } else { "Removed from favourites" });
        self.refresh_favourites();
    }

    /// Shows again the info of the browse items of every window, as what it reports has changed elsewhere.
    fn refresh_browse_info(&self) {
        for window in self.app_windows() {
            for page in window.imp().tab_view.pages().iter::<adw::TabPage>().flatten() {
                if let Ok(browse) = page.child().downcast::<BrowseView>() {
                    browse.refresh_item_info();
                }
            }
        }
    }

    /// Shows again which items are favourites, and which ratings, on the browse items, the playlist's names and the
    /// viewer's button of every window.
    pub fn refresh_favourites(&self) {
        for window in self.app_windows() {
            window.imp().viewer.refresh_favourite();
            if let Some(panel) = window.imp().playlist_panel.get() {
                panel.refresh_favourites();
            }
            for page in window.imp().tab_view.pages().iter::<adw::TabPage>().flatten() {
                if let Ok(browse) = page.child().downcast::<BrowseView>() {
                    browse.refresh_favourites();
                }
            }
        }
    }

    /// Removes the items in front of the user from the playlist if they are all in it, and otherwise adds them.
    fn toggle_in_playlist(&self) {
        let targets = self.playlist_targets();
        if targets.is_empty() {
            self.announce_playlist("Nothing is selected to add to the playlist");
        } else if playlist::with(|list| targets.iter().all(|target| list.contains(target))) {
            self.remove_from_playlist(&targets);
        } else {
            self.add_to_playlist_later(targets, true);
        }
    }

    /// Adds the pictures and videos among `targets` to the playlist, and those in and under the ones that are folders.
    /// With `toggle`, if they are all in it already, they are removed instead. The folders are read on a worker thread,
    /// so a large one does not freeze the window.
    fn add_to_playlist_later(&self, targets: Vec<Location>, toggle: bool) {
        let show_hidden = self.show_hidden();
        let weak = self.downgrade();
        glib::spawn_future_local(async move {
            let found = gio::spawn_blocking(move || media_among(&targets, show_hidden)).await;
            let (Some(window), Ok(files)) = (weak.upgrade(), found) else { return };
            window.add_to_playlist(&files, toggle);
        });
    }

    fn add_to_playlist(&self, files: &[Location], toggle: bool) {
        if files.is_empty() {
            self.announce_playlist("There are no pictures or videos to add");
            return;
        }
        if toggle && playlist::with(|list| files.iter().all(|file| list.contains(file))) {
            self.remove_from_playlist(files);
            return;
        }
        let added = playlist::with(|list| list.add(files.iter().cloned()));
        crate::debug_log!("playlist-debug: window add_to_playlist files={} added={added}", files.len());
        if added == 0 {
            self.announce_playlist("Already in the playlist");
            return;
        }
        self.announce_playlist(&format!("Added {} to the playlist", count_text(files, added)));
        self.playlist_changed();
    }

    /// Removes `paths` from the playlist, and whatever is under those that are folders.
    fn remove_from_playlist(&self, paths: &[Location]) {
        let removed = playlist::with(|list| list.remove_under(paths));
        crate::debug_log!("playlist-debug: window remove_from_playlist paths={} removed={removed}", paths.len());
        if removed == 0 {
            self.announce_playlist("Not in the playlist");
            return;
        }
        self.announce_playlist(&format!("Removed {} from the playlist", count_text(paths, removed)));
        self.playlist_changed();
    }

    /// Saves the playlist and has every window show it as it is now.
    fn playlist_changed(&self) {
        crate::debug_log!("playlist-debug: window playlist_changed len={}", playlist::with(|list| list.len()));
        self.cache_playlist_durations();
        self.save_playlist();
        for window in self.app_windows() {
            window.show_playlist_change();
        }
    }

    /// Saves the playlist with the item it is on, and has every window mark that item.
    fn playlist_position_changed(&self) {
        crate::debug_log!("playlist-debug: window playlist_position_changed current={:?}", playlist::with(|list| list.current()));
        self.save_playlist();
        for window in self.app_windows() {
            if let Some(panel) = window.imp().playlist_panel.get() {
                panel.refresh_current();
            }
        }
    }

    fn save_playlist(&self) {
        if let Err(err) = playlist::save() {
            eprintln!("rsimgv: could not save the playlist: {err}");
            self.notify_error(&format!("Could not save the playlist: {err}"));
        }
    }

    /// Reads the durations the playlist does not have yet, so saving it writes every length that is known.
    fn cache_playlist_durations(&self) {
        let missing: Vec<Location> = playlist::with(|list| {
            list.order().iter().filter(|path| list.duration(path).is_none()).cloned().collect()
        });
        let info = MediaInfo::shared();
        for path in missing {
            let Some((mtime, size)) = stamp(&path) else { continue };
            if let Some(duration) = info.get(&path, mtime, size).and_then(|metadata| metadata.duration) {
                playlist::with(|list| list.set_duration(&path, duration));
            }
        }
    }

    /// The application's windows of this kind, which share the playlist.
    fn app_windows(&self) -> Vec<Window> {
        let Some(app) = self.application() else { return vec![self.clone()] };
        app.windows().into_iter().filter_map(|window| window.downcast::<Window>().ok()).collect()
    }

    /// Shows the playlist as it is now: in the panel, on the browse items, and in the viewer if it is showing the
    /// playlist. The viewer goes back to browsing if nothing is left to show.
    fn show_playlist_change(&self) {
        let imp = self.imp();
        crate::debug_log!("playlist-debug: window show_playlist_change playing={}", imp.playlist_playing.get());
        self.set_action_state("playlist-shuffle", playlist::with(|list| list.is_shuffled()).to_variant());
        if let Some(panel) = imp.playlist_panel.get() {
            panel.refresh();
        }
        for page in imp.tab_view.pages().iter::<adw::TabPage>().flatten() {
            if let Ok(browse) = page.child().downcast::<BrowseView>() {
                browse.refresh_playlist_marks();
            }
        }
        if imp.playlist_playing.get() {
            let items = playlist::with(|list| list.order().to_vec());
            if items.is_empty() {
                self.close_viewer();
            } else if imp.viewer.resident_path().is_some_and(|shown| items.contains(&shown)) {
                // The item shown is still there: keep it loaded, at its new place.
                imp.viewer.update_paths(items);
            } else if let Some(index) = playlist::with(|list| list.resume_index()) {
                // What was shown is gone from the playlist: show the item the playlist is on,
                // not whatever happens to sit at the viewer's old place in the new list.
                self.play_playlist_at(index);
            }
        }
    }

    /// Shows the playlist in the viewer, from the item it was left on. If it is showing already, it stays on its item.
    fn play_playlist(&self) {
        let imp = self.imp();
        // When the viewer already shows the playlist's current item there is nothing to load: it
        // stays loaded and playing, and only the viewer's steps change hands -- from the folder's
        // items to the playlist's (or the reverse link, when it was showing the folder). When it
        // does not, the playlist takes the viewer over and its current item is loaded.
        let showing_current = imp.viewer.resident_path().is_some_and(|shown| {
            playlist::with(|list| list.current_path().is_some_and(|path| path == &shown))
        });
        if showing_current {
            if imp.playlist_playing.get() && imp.viewer_open.get() {
                return;
            }
            let shown = imp.viewer.resident_path().expect("the viewer shows the playlist's current item");
            imp.last_playback.set(PlaybackSource::Playlist);
            imp.playlist_playing.set(true);
            self.apply_folder_end();
            imp.viewer.update_paths(playlist::with(|list| list.order().to_vec()));
            if imp.viewer_open.get() {
                self.playlist_item_shown(&shown);
            } else {
                self.show_viewer_page();
                imp.viewer.resume();
            }
            return;
        }
        match playlist::with(|list| list.resume_index()) {
            Some(index) => self.play_playlist_at(index),
            None => self.announce_playlist("The playlist is empty"),
        }
    }

    /// Shows the next or previous item in the playlist, going round the ends. If the viewer is not showing the playlist
    /// it starts to, from the item it was left on, leaving the folder shown as it is.
    fn step_playlist(&self, forward: bool) {
        if !self.imp().playlist_playing.get() {
            self.play_playlist();
            return;
        }
        let (target, current, len) = playlist::with(|list| (list.step_index(forward), list.current(), list.len()));
        crate::debug_log!("playlist-debug: window step_playlist forward={forward} current={current:?} target={target:?} len={len}");
        // With repeat off, going past either end stops there instead of going round.
        let at_end = current.is_some_and(|current| if forward { current + 1 == len } else { current == 0 });
        if at_end && !crate::settings::app_settings().boolean("playlist.repeat") {
            self.announce_playlist("The end of the playlist");
            return;
        }
        if let Some(target) = target.filter(|target| Some(*target) != current) {
            self.imp().viewer.delay_next_video();
            self.play_playlist_at(target);
        }
    }

    /// Shows the first or last item in the playlist.
    fn jump_playlist(&self, last: bool) {
        let (len, current) = playlist::with(|list| (list.len(), list.current()));
        let Some(end) = len.checked_sub(1) else {
            self.announce_playlist("The playlist is empty");
            return;
        };
        let target = if last { end } else { 0 };
        if !self.imp().playlist_playing.get() || current != Some(target) {
            self.play_playlist_at(target);
        }
    }

    /// Shows the playlist's item at `index` in the viewer, if there is one.
    fn play_playlist_at(&self, index: usize) {
        let imp = self.imp();
        imp.last_playback.set(PlaybackSource::Playlist);
        crate::debug_log!("playlist-debug: window play_playlist_at index={index} playing={}", imp.playlist_playing.get());
        let items = playlist::with(|list| list.order().to_vec());
        if index >= items.len() {
            return;
        }
        playlist::with(|list| list.set_current(index));
        let len = items.len();
        self.show_in_viewer(items, index, true);
        self.announce_playlist(&format!("Playlist: item {} of {len}", index + 1));
        self.playlist_position_changed();
    }

    /// Notes that the viewer shows the playlist's item `path`, by any way it got there, marks it as played, and says
    /// so if it is not there. The file is looked for on a worker thread, as it may be on a slow disk.
    fn playlist_item_shown(&self, path: &Location) {
        let played = playlist::with(|list| list.mark_played(path));
        if playlist::with(|list| list.set_current_path(path)) {
            self.playlist_position_changed();
        } else if played {
            // The item is already the current one, so only what has been played changed, and the file keeps that.
            self.save_playlist();
        }
        // Every window's panel marks the item, as the playlist is shared between them.
        if played {
            for window in self.app_windows() {
                if let Some(panel) = window.imp().playlist_panel.get() {
                    panel.refresh();
                }
            }
        }
        let path = path.clone();
        let weak = self.downgrade();
        glib::spawn_future_local(async move {
            let name = path.name();
            let exists = !matches!(vfs::stat(&path).await, Err(vfs::VfsError::NotFound));
            if let (false, Some(window)) = (exists, weak.upgrade()) {
                window.notify_error(&format!("{name} is not there any more"));
            }
        });
    }

    /// Shows the playlist beside the browse view, on the side opposite the sidebar, or hides it. While it is in a window
    /// of its own, that window is brought forward instead.
    fn toggle_playlist_panel(&self) {
        let imp = self.imp();
        if imp.viewer.is_editing_image() {
            return;
        }
        if let Some(detached) = imp.playlist_window.borrow().as_ref() {
            gtk::prelude::GtkWindowExt::present(detached);
            return;
        }
        let split = self.active_playlist_split();
        split.set_show_sidebar(!split.show_sidebar());
        self.update_context_highlights();
    }

    /// The split view the playlist is beside now: the viewer's while it is shown, else the browse view's.
    fn active_playlist_split(&self) -> OverlaySplitView {
        let imp = self.imp();
        if self.viewer_is_open() {
            imp.viewer.playlist_split()
        } else {
            (*imp.playlist_split).clone()
        }
    }

    /// Sets up the playlist's two split views, the browse view's and the viewer's: their sidebars are on the end side,
    /// they collapse together, and their openness is kept as the playlist's. Then the playlist is put beside the page.
    fn setup_playlist_splits(&self, settings: &Settings) {
        let imp = self.imp();
        let browse = (*imp.playlist_split).clone();
        let viewer = imp.viewer.playlist_split();
        imp.playlist_shown.set(settings.boolean("playlist.shown"));
        let width = settings.int("playlist.width");
        for split in [&browse, &viewer] {
            split.set_user_sidebar_width((width > 0).then_some(width));
            split.set_sidebar_position(gtk::PackType::End);
            // Docked, the playlist can narrow to 180px; in its own window it has no such limit.
            split.set_min_sidebar_width(180);
            split.connect_show_sidebar_changed({
                let weak = self.downgrade();
                move |view, shown| {
                    // A split view with no playlist beside it opening or closing says nothing about the playlist.
                    if view.sidebar().is_none() {
                        return;
                    }
                    if let Some(window) = weak.upgrade() {
                        // Edit mode hides the playlist sidebar temporarily; that is not the user closing it.
                        if window.imp().viewer.is_editing_image() {
                            return;
                        }
                        window.imp().playlist_shown.set(shown);
                    }
                }
            });
        }
        browse.bind_property("collapsed", &viewer, "collapsed").sync_create().build();
        self.place_playlist();
    }

    /// Puts the playlist's sidebar in the split view of the page on show, open or closed as it was, and takes it out of
    /// the other. While the playlist is in a window of its own, neither split view holds it.
    fn place_playlist(&self) {
        let imp = self.imp();
        let Some(panel) = imp.playlist_panel.get() else { return };
        let active = self.active_playlist_split();
        let browse = (*imp.playlist_split).clone();
        let viewer = imp.viewer.playlist_split();
        let idle = if active == browse { viewer } else { browse };
        idle.set_sidebar(None::<&gtk::Widget>);
        idle.set_show_sidebar(false);
        if imp.playlist_window.borrow().is_some() {
            active.set_sidebar(None::<&gtk::Widget>);
            return;
        }
        let content = panel.content();
        if let Some(parent) = content.parent().and_downcast::<gtk::Box>() {
            parent.remove(content);
        }
        active.set_sidebar(Some(content));
        active.set_show_sidebar(imp.playlist_shown.get());
    }

    /// Takes the playlist out of both split views, so it can be put in a window of its own.
    fn clear_playlist_sidebars(&self) {
        let imp = self.imp();
        for split in [(*imp.playlist_split).clone(), imp.viewer.playlist_split()] {
            split.set_sidebar(None::<&gtk::Widget>);
            split.set_show_sidebar(false);
        }
    }

    /// Shuffles the order the playlist plays in, or puts back the order its items were made in, and shows the change.
    fn toggle_playlist_shuffle(&self) {
        let on = !playlist::with(|list| list.is_shuffled());
        playlist::with(|list| list.set_shuffled(on));
        self.playlist_changed();
    }

    /// Takes the playlist out into a window of its own, or puts it back beside the browse view.
    fn toggle_detached_playlist(&self) {
        let settings = crate::settings::app_settings();
        if self.imp().playlist_window.borrow().is_some() {
            self.attach_playlist(&settings);
        } else {
            self.detach_playlist(&settings);
        }
    }

    /// Moves the playlist from beside the browse view into a window of its own. That window takes this window's actions,
    /// so its buttons and the playlist's actions work from it.
    fn detach_playlist(&self, settings: &Settings) {
        let imp = self.imp();
        let Some(panel) = imp.playlist_panel.get() else { return };
        let content = panel.content();
        self.clear_playlist_sidebars();
        let holder = gtk::Box::new(gtk::Orientation::Vertical, 0);
        holder.append(content);

        let attach = gtk::Button::from_icon_name("view-restore-symbolic");
        attach.set_tooltip_text(Some("Put the playlist back beside the browse view"));
        attach.set_action_name(Some("win.playlist-detach"));
        let header = adw::HeaderBar::new();
        header.pack_end(&attach);
        apply_playlist_header_style(&header, &settings.string("playlist.window.headerbar"));
        let toolbar = adw::ToolbarView::new();
        toolbar.add_top_bar(&header);
        toolbar.set_content(Some(&holder));

        let window = adw::Window::new();
        window.set_title(Some("Playlist"));
        window.set_default_size(settings.int("playlist.window.width"), settings.int("playlist.window.height"));
        window.set_transient_for(Some(self.upcast_ref::<gtk::Window>()));
        adw::prelude::AdwWindowExt::set_content(&window, Some(&toolbar));
        window.insert_action_group("win", Some(self));
        let weak = self.downgrade();
        let closing = settings.clone();
        window.connect_close_request(move |detached| {
            save_playlist_window_size(detached, &closing);
            if let Some(window) = weak.upgrade() {
                window.imp().playlist_window.take();
                window.reattach_playlist();
                save_playlist_layout(&window, &closing);
            }
            glib::Propagation::Proceed
        });
        gtk::prelude::GtkWindowExt::present(&window);
        imp.playlist_window.replace(Some(window));
        imp.playlist_header.replace(Some(header));
        self.set_action_state("playlist-detach", true.to_variant());
        save_playlist_layout(self, settings);
    }

    /// Puts the playlist back beside the browse view, and closes the window it was in.
    fn attach_playlist(&self, settings: &Settings) {
        let detached = self.imp().playlist_window.take();
        self.reattach_playlist();
        if let Some(window) = detached {
            window.close();
        }
        save_playlist_layout(self, settings);
    }

    /// Moves the playlist's widget back beside the browse view, and shows it there.
    fn reattach_playlist(&self) {
        let imp = self.imp();
        let Some(panel) = imp.playlist_panel.get() else { return };
        let content = panel.content();
        if let Some(parent) = content.parent().and_downcast::<gtk::Box>() {
            parent.remove(content);
        }
        imp.playlist_header.take();
        self.set_action_state("playlist-detach", false.to_variant());
        self.place_playlist();
    }

    /// Adds what the viewer shows, or the marked items while browsing, to the end of the playlist.
    fn add_current_to_playlist(&self) {
        let targets = self.playlist_targets();
        if targets.is_empty() {
            self.announce_playlist("Nothing is selected to add to the playlist");
        } else {
            self.add_to_playlist_later(targets, false);
        }
    }

    /// Asks for files whose pictures and videos are added to the playlist.
    fn choose_files_to_add(&self) {
        let dialog = gtk::FileDialog::builder().title("Add to Playlist").build();
        let weak = self.downgrade();
        dialog.open_multiple(Some(self), None::<&gio::Cancellable>, move |result| {
            let Some(files) = result.ok() else { return };
            let paths: Vec<Location> = files.iter::<gio::File>().flatten().filter_map(|file| vfs::from_gio(&file)).collect();
            if let Some(window) = weak.upgrade() {
                window.add_to_playlist_later(paths, false);
            }
        });
    }

    /// Asks for a folder whose pictures and videos are added to the playlist.
    fn choose_directory_to_add(&self) {
        let dialog = gtk::FileDialog::builder().title("Add Folder to Playlist").build();
        let weak = self.downgrade();
        dialog.select_folder(Some(self), None::<&gio::Cancellable>, move |result| {
            let Some(path) = result.ok().and_then(|folder| vfs::from_gio(&folder)) else { return };
            if let Some(window) = weak.upgrade() {
                window.add_to_playlist_later(vec![path], false);
            }
        });
    }

    /// Takes the item the playlist is on out of it.
    fn remove_current_from_playlist(&self) {
        match playlist::with(|list| list.current()) {
            Some(index) if playlist::with(|list| list.remove_at(index)) => self.playlist_changed(),
            _ => self.announce_playlist("Nothing is playing to remove from the playlist"),
        }
    }

    /// Saves the playlist to the file it was loaded from or saved to, or asks for a file if it has none.
    fn save_playlist_current(&self) {
        match playlist::with(|list| list.source().cloned()) {
            Some(path) => self.write_playlist_file(path),
            None => self.choose_playlist_to_save(),
        }
    }

    /// Asks for the address of a playlist to load.
    fn ask_playlist_url(&self) {
        let entry = gtk::Entry::new();
        entry.set_placeholder_text(Some("https://example.com/playlist.m3u8"));
        entry.set_activates_default(true);
        let dialog = adw::AlertDialog::new(Some("Load Playlist from URL"), Some("Only pictures and videos the app can open are kept."));
        adw::prelude::AlertDialogExt::add_response(&dialog, "cancel", "Cancel");
        adw::prelude::AlertDialogExt::add_response(&dialog, "load", "Load");
        adw::prelude::AlertDialogExt::set_default_response(&dialog, Some("load"));
        adw::prelude::AlertDialogExt::set_close_response(&dialog, "cancel");
        adw::prelude::AlertDialogExt::set_extra_child(&dialog, Some(&entry));
        let weak = self.downgrade();
        adw::prelude::AlertDialogExt::connect_response(&dialog, None, move |_, response| {
            let url = entry.text().trim().to_owned();
            if response != "load" || url.is_empty() {
                return;
            }
            if let Some(window) = weak.upgrade() {
                window.load_playlist_url(url);
            }
        });
        adw::prelude::AdwDialogExt::present(&dialog, Some(self));
    }

    /// Reads the playlist at `url`, in whatever scheme the address names, and offers it as a file would be. Its items are
    /// read as absolute paths, since a remote playlist has no folder of its own to find them in.
    fn load_playlist_url(&self, url: String) {
        let weak = self.downgrade();
        glib::spawn_future_local(async move {
            let fetch = url.clone();
            let read = gio::spawn_blocking(move || {
                gio::File::for_uri(&fetch)
                    .load_contents(None::<&gio::Cancellable>)
                    .map(|(bytes, _)| playlist_from_bytes(&bytes, &Location::local("/")))
            })
            .await;
            let Some(window) = weak.upgrade() else { return };
            match read {
                Ok(Ok(loaded)) => window.offer_loaded_playlist(&url, loaded, None),
                Ok(Err(err)) => window.report_playlist_problem(&format!("Could not read {url}: {err}")),
                Err(_) => window.report_playlist_problem(&format!("Reading {url} panicked")),
            }
        });
    }

    /// Asks for a playlist file, and loads it.
    fn choose_playlist_to_load(&self) {
        let dialog = gtk::FileDialog::builder().title("Load Playlist").filters(&playlist_file_filters()).build();
        let weak = self.downgrade();
        dialog.open(Some(self), None::<&gio::Cancellable>, move |result| {
            let Some(path) = result.ok().and_then(|file| vfs::from_gio(&file)) else { return };
            if let Some(window) = weak.upgrade() {
                window.load_playlist_file(path);
            }
        });
    }

    /// Reads the playlist file `path` on a worker thread, then takes what it holds into the playlist, asking first
    /// whether to replace what is there.
    fn load_playlist_file(&self, path: Location) {
        let weak = self.downgrade();
        glib::spawn_future_local(async move {
            let name = path.name();
            let source = path.clone();
            let read = gio::spawn_blocking(move || read_playlist_file(&path)).await;
            let Some(window) = weak.upgrade() else { return };
            let loaded = match read {
                Ok(Ok(loaded)) => loaded,
                Ok(Err(err)) => {
                    window.report_playlist_problem(&format!("Could not read {name}: {err}"));
                    return;
                }
                Err(_) => {
                    window.report_playlist_problem(&format!("Reading {name} panicked"));
                    return;
                }
            };
            window.offer_loaded_playlist(&name, loaded, Some(source));
        });
    }

    /// Offers a playlist that was read. It becomes the playlist if the playlist is empty; otherwise the user is asked whether
    /// it replaces the playlist or is added to its end. `source` is the file it was read from, if any.
    fn offer_loaded_playlist(&self, name: &str, loaded: format::Parsed, source: Option<Location>) {
        if loaded.paths.is_empty() {
            self.report_playlist_problem(&format!("{name} has no pictures or videos on this computer"));
        } else if playlist::with(|list| list.is_empty()) {
            self.take_loaded_playlist(loaded, true, source);
        } else {
            self.confirm_replace_playlist(name, loaded, source);
        }
    }

    /// Asks whether the file called `name` replaces the playlist or is added to its end.
    fn confirm_replace_playlist(&self, name: &str, loaded: format::Parsed, source: Option<Location>) {
        let dialog = adw::AlertDialog::new(Some("Load Playlist"), Some(&format!("The playlist already has items. Replace them with {name}, or add it to the end?")));
        adw::prelude::AlertDialogExt::add_response(&dialog, "cancel", "Cancel");
        adw::prelude::AlertDialogExt::add_response(&dialog, "add", "Add to End");
        adw::prelude::AlertDialogExt::add_response(&dialog, "replace", "Replace");
        adw::prelude::AlertDialogExt::set_response_appearance(&dialog, "replace", adw::ResponseAppearance::Destructive);
        adw::prelude::AlertDialogExt::set_default_response(&dialog, Some("add"));
        adw::prelude::AlertDialogExt::set_close_response(&dialog, "cancel");
        let weak = self.downgrade();
        let loaded = RefCell::new(Some((loaded, source)));
        adw::prelude::AlertDialogExt::connect_response(&dialog, None, move |_, response| {
            let (Some(window), Some((loaded, source))) = (weak.upgrade(), loaded.take()) else { return };
            match response {
                "replace" => window.take_loaded_playlist(loaded, true, source),
                "add" => window.take_loaded_playlist(loaded, false, None),
                _ => {}
            }
        });
        adw::prelude::AdwDialogExt::present(&dialog, Some(self));
    }

    /// Makes the playlist what was loaded, or adds it to the end. Gives how many items the playlist then
    /// held from it and how many entries were left out. The caller says how it went and shows the change.
    fn apply_loaded_playlist(&self, loaded: format::Parsed, replace: bool, source: Option<Location>) -> (usize, usize) {
        let format::Parsed { paths, titles, durations, skipped, state } = loaded;
        let saved = paths.clone();
        let entries = paths.into_iter().zip(titles);
        let count = playlist::with(|list| {
            let count = if replace {
                list.clear();
                list.set_source(source);
                list.add_with_titles(entries);
                list.apply_state(state, &saved);
                list.len()
            } else {
                // The order the loaded playlist was shuffled into and what it had played belong to it alone, so they
                // are not applied to the playlist they are added to.
                list.add_with_titles(entries)
            };
            for (path, duration) in saved.iter().zip(durations) {
                if let Some(seconds) = duration {
                    list.set_duration(path, seconds);
                }
            }
            count
        });
        (count, skipped)
    }

    /// Makes the playlist what was loaded, or adds it to the end, and says how that went.
    fn take_loaded_playlist(&self, loaded: format::Parsed, replace: bool, source: Option<Location>) {
        let (count, skipped) = self.apply_loaded_playlist(loaded, replace, source);
        let mut text = format!("Loaded {count} {}", if count == 1 { "item" } else { "items" });
        if skipped > 0 {
            text.push_str(&format!(", leaving out {skipped} that {} not a picture or video on this computer", if skipped == 1 { "is" } else { "are" }));
        }
        self.announce_playlist(&text);
        self.playlist_changed();
    }

    /// Asks where to save the playlist, and saves it there.
    fn choose_playlist_to_save(&self) {
        if playlist::with(|list| list.is_empty()) {
            self.announce_playlist("The playlist is empty");
            return;
        }
        let dialog = gtk::FileDialog::builder().title("Save Playlist").initial_name("playlist.xspf").filters(&playlist_file_filters()).build();
        let weak = self.downgrade();
        dialog.save(Some(self), None::<&gio::Cancellable>, move |result| {
            let Some(path) = result.ok().and_then(|file| vfs::from_gio(&file)) else { return };
            if let Some(window) = weak.upgrade() {
                window.write_playlist_file(path);
            }
        });
    }

    /// Writes the playlist to `path`, in the format its extension names. A name without one becomes an XSPF file.
    fn write_playlist_file(&self, path: Location) {
        if !path.is_local() {
            self.report_playlist_problem("A playlist can only be saved to a file on this computer");
            return;
        }
        let (path, file_format) = match Format::from_path(&path) {
            Some(file_format) => (path, file_format),
            None => {
                let mut name = path.file_name().unwrap_or_default();
                name.push(".xspf");
                let folder = path.parent().unwrap_or_else(|| path.clone());
                (folder.join(name), Format::Xspf)
            }
        };
        self.cache_playlist_durations();
        let (entries, state) = playlist::with(|list| {
            // XSPF keeps each item's shuffle place, played state and title with the item, so it lists the made order.
            // The other formats list the order the panel shows and keep the made order in their own state.
            let order = if file_format == Format::Xspf { list.items() } else { list.order() };
            let entries: Vec<format::Item> = order.iter().map(|path| (path.clone(), list.title(path), list.duration(path))).collect();
            let state = if file_format == Format::Xspf { list.state() } else { list.export_state() };
            (entries, state)
        });
        let text = format::write(file_format, &entries, &state);
        let weak = self.downgrade();
        glib::spawn_future_local(async move {
            let name = path.name();
            let saved = path.clone();
            let written = gio::spawn_blocking(move || {
                let file = path.as_local_path().ok_or(std::io::ErrorKind::Unsupported)?;
                crate::storage::atomic_file::write(file, text.as_bytes())
            })
            .await;
            let Some(window) = weak.upgrade() else { return };
            match written {
                Ok(Ok(())) => {
                    playlist::with(|list| list.set_source(Some(saved)));
                    window.announce_playlist(&format!("Saved the playlist as {name}"));
                }
                Ok(Err(err)) => window.report_playlist_problem(&format!("Could not save {name}: {err}")),
                Err(_) => window.report_playlist_problem(&format!("Saving {name} panicked")),
            }
        });
    }

    /// Sorts the playlist by `column`, highest first if `descending`, and shows the change. Length is read first where it
    /// is not known, so that sort waits for those readings.
    fn sort_playlist(&self, column: SortColumn, descending: bool) {
        match column {
            SortColumn::Name => {
                playlist::with(|list| {
                    let keys: HashMap<Location, String> = list.order().iter().map(|path| (path.clone(), list.title(path).to_lowercase())).collect();
                    list.sort_shown_by(|path| keys[path].clone(), descending);
                });
                self.playlist_changed();
            }
            SortColumn::Filename => {
                playlist::with(|list| list.sort_shown_by(|path| path.display().to_lowercase(), descending));
                self.playlist_changed();
            }
            SortColumn::Length => self.sort_playlist_by_length(descending),
        }
    }

    /// Sorts the playlist by length. The lengths are read from the files where the metadata is not known, and the sort
    /// happens once they all are.
    fn sort_playlist_by_length(&self, descending: bool) {
        let info = MediaInfo::shared();
        let paths = playlist::with(|list| list.order().to_vec());
        let finish = {
            let weak = self.downgrade();
            let info = info.clone();
            Rc::new(move || {
                let Some(window) = weak.upgrade() else { return };
                playlist::with(|list| {
                    let keys: HashMap<Location, i64> = list.order().iter().map(|path| (path.clone(), duration_millis(&info, path))).collect();
                    list.sort_shown_by(|path| keys[path], descending);
                });
                window.playlist_changed();
            })
        };
        let waiting = Rc::new(Cell::new(0usize));
        for path in &paths {
            let Some((mtime, size)) = stamp(path) else { continue };
            waiting.set(waiting.get() + 1);
            let done = {
                let waiting = waiting.clone();
                let finish = finish.clone();
                move || {
                    waiting.set(waiting.get() - 1);
                    if waiting.get() == 0 {
                        finish();
                    }
                }
            };
            if info.request(path, mtime, size, || true, done).is_some() {
                waiting.set(waiting.get() - 1);
            }
        }
        if waiting.get() == 0 {
            finish();
        }
    }

    /// Asks for the title of the item at `index` in the playlist, and gives it the one entered. An empty title takes back
    /// the file name.
    fn edit_playlist_title(&self, index: usize) {
        let Some(path) = playlist::with(|list| list.order().get(index).cloned()) else { return };
        let title = playlist::with(|list| list.title(&path));
        let entry = gtk::Entry::new();
        entry.set_text(&title);
        entry.set_activates_default(true);
        let dialog = adw::AlertDialog::new(Some("Edit Title"), Some("The title is shown in the playlist. Leave it empty to show the file name."));
        adw::prelude::AlertDialogExt::add_response(&dialog, "cancel", "Cancel");
        adw::prelude::AlertDialogExt::add_response(&dialog, "save", "Save");
        adw::prelude::AlertDialogExt::set_default_response(&dialog, Some("save"));
        adw::prelude::AlertDialogExt::set_close_response(&dialog, "cancel");
        adw::prelude::AlertDialogExt::set_extra_child(&dialog, Some(&entry));
        let weak = self.downgrade();
        adw::prelude::AlertDialogExt::connect_response(&dialog, None, move |_, response| {
            if response != "save" {
                return;
            }
            playlist::with(|list| list.set_title(&path, &entry.text()));
            if let Some(window) = weak.upgrade() {
                window.playlist_changed();
            }
        });
        adw::prelude::AdwDialogExt::present(&dialog, Some(self));
    }

    /// Asks whether the file at `path` is deleted from the disk. It is deleted for good, not moved to the trash, and then
    /// it is taken out of the playlist.
    fn confirm_delete_from_disk(&self, path: Location) {
        let name = path.name();
        let dialog = adw::AlertDialog::new(Some("Delete from Disk?"), Some(&format!("{name} will be deleted for good. This cannot be undone.")));
        adw::prelude::AlertDialogExt::add_response(&dialog, "cancel", "Cancel");
        adw::prelude::AlertDialogExt::add_response(&dialog, "delete", "Delete");
        adw::prelude::AlertDialogExt::set_response_appearance(&dialog, "delete", adw::ResponseAppearance::Destructive);
        adw::prelude::AlertDialogExt::set_default_response(&dialog, Some("cancel"));
        adw::prelude::AlertDialogExt::set_close_response(&dialog, "cancel");
        let weak = self.downgrade();
        adw::prelude::AlertDialogExt::connect_response(&dialog, None, move |_, response| {
            if response != "delete" {
                return;
            }
            if let Some(window) = weak.upgrade() {
                window.delete_from_disk(&path, &name);
            }
        });
        adw::prelude::AdwDialogExt::present(&dialog, Some(self));
    }

    /// Deletes the file at `path` from the disk, and takes it out of the playlist, if it could be deleted. A file that
    /// is not local is deleted on a worker thread.
    fn delete_from_disk(&self, path: &Location, name: &str) {
        if path.is_local() {
            let deleted = vfs::blocking::provider_for(path).and_then(|provider| provider.delete(path));
            self.finish_delete(path, name, deleted);
            return;
        }
        let (weak, path, name) = (self.downgrade(), path.clone(), name.to_owned());
        glib::spawn_future_local(async move {
            let deleted = vfs::delete(&path).await;
            if let Some(window) = weak.upgrade() {
                window.finish_delete(&path, &name, deleted);
            }
        });
    }

    fn finish_delete(&self, path: &Location, name: &str, deleted: Result<(), vfs::VfsError>) {
        if let Err(err) = deleted {
            self.notify_error(&format!("Could not delete {name}: {err}"));
            return;
        }
        self.remove_from_playlist(std::slice::from_ref(path));
    }

    /// Shows the file or folder at `path` in the browse view, with it selected in its folder, leaving the viewer if it is shown.
    fn reveal_path(&self, path: &Location) {
        if self.viewer_is_open() {
            self.close_viewer();
        }
        self.open_path(path, Destination::CurrentTab, true);
    }

    /// Sets the state of this window's action `name`, which shows the playlist's state.
    fn set_action_state(&self, name: &str, state: glib::Variant) {
        if let Some(action) = self.lookup_action(name).and_downcast::<gio::SimpleAction>() {
            action.set_state(&state);
        }
    }

    /// Asks whether to clear the playlist, and clears it.
    fn confirm_clear_playlist(&self) {
        let len = playlist::with(|list| list.len());
        if len == 0 {
            return;
        }
        let dialog = adw::AlertDialog::new(Some("Clear the Playlist?"), Some(&format!("{len} {} will be taken off the playlist. The files stay where they are.", if len == 1 { "item" } else { "items" })));
        adw::prelude::AlertDialogExt::add_response(&dialog, "cancel", "Cancel");
        adw::prelude::AlertDialogExt::add_response(&dialog, "clear", "Clear");
        adw::prelude::AlertDialogExt::set_response_appearance(&dialog, "clear", adw::ResponseAppearance::Destructive);
        adw::prelude::AlertDialogExt::set_default_response(&dialog, Some("cancel"));
        adw::prelude::AlertDialogExt::set_close_response(&dialog, "cancel");
        let weak = self.downgrade();
        adw::prelude::AlertDialogExt::connect_response(&dialog, None, move |_, response| {
            if response != "clear" {
                return;
            }
            playlist::with(|list| list.clear());
            if let Some(window) = weak.upgrade() {
                window.playlist_changed();
            }
        });
        adw::prelude::AdwDialogExt::present(&dialog, Some(self));
    }

    /// Asks whether to clear `cache`, once it is measured, and clears it: its files on disk and, for thumbnails
    /// and frames, what is kept in memory. `done`, if given, is called on the main loop once the clear is over.
    pub fn confirm_clear_cache(&self, cache: Cache, done: Option<Rc<dyn Fn()>>) {
        let weak = self.downgrade();
        caches::measure_async(cache, move |(files, bytes)| {
                let Some(window) = weak.upgrade() else { return };
                if files == 0 {
                    window.notify(&format!("The {} cache is already empty", cache.label()));
                    if let Some(done) = done {
                        done();
                    }
                    return;
                }
                let (title, made_again) = match cache {
                    Cache::Thumbnails => ("Clear the thumbnail cache?", "Thumbnails are made again when next shown."),
                    Cache::Frames => ("Clear the video frame cache?", "Frames are made again when next wanted."),
                    Cache::Durations => ("Clear the duration cache?", "How long a video is is worked out again when its frames are next wanted."),
                    Cache::Copies => ("Clear the file copy cache?", "Copies are made again when next needed."),
                    Cache::All => ("Clear all caches?", "Everything is made or copied again when next wanted."),
                };
                let dialog = adw::AlertDialog::new(
                    Some(title),
                    Some(&format!(
                        "{} in {} will be deleted, on disk and in memory. Your pictures and videos are not touched. {}",
                        glib::format_size(bytes),
                        caches::files_text(files),
                        made_again
                    )),
                );
                adw::prelude::AlertDialogExt::add_response(&dialog, "cancel", "Cancel");
                adw::prelude::AlertDialogExt::add_response(&dialog, "clear", "Clear");
                adw::prelude::AlertDialogExt::set_response_appearance(&dialog, "clear", adw::ResponseAppearance::Destructive);
                adw::prelude::AlertDialogExt::set_default_response(&dialog, Some("cancel"));
                adw::prelude::AlertDialogExt::set_close_response(&dialog, "cancel");
                let weak = window.downgrade();
                adw::prelude::AlertDialogExt::connect_response(&dialog, None, move |_, response| {
                    if response != "clear" {
                        return;
                    }
                    if let Some(window) = weak.upgrade() {
                        window.clear_cache(cache, done.clone());
                    }
                });
                adw::prelude::AdwDialogExt::present(&dialog, Some(&window));
        });
    }

    /// Clears `cache`: what is kept of it in memory is let go now, and its files on disk are deleted on a worker
    /// thread, so a large cache does not hold up the window. Says what was cleared, and shows thumbnails again.
    fn clear_cache(&self, cache: Cache, done: Option<Rc<dyn Fn()>>) {
        let thumbnails = crate::fs::thumbnail::Thumbnails::shared();
        match cache {
            Cache::Thumbnails | Cache::All => thumbnails.clear_memory_stills(),
            _ => {}
        }
        match cache {
            Cache::Frames | Cache::All => thumbnails.clear_memory_frames(),
            _ => {}
        }
        let weak = self.downgrade();
        caches::clear_async(cache, move |cleared| {
                if let Some(window) = weak.upgrade() {
                    let mut text = format!(
                        "Cleared {}: {} in {}",
                        cache.label(),
                        glib::format_size(cleared.bytes),
                        caches::files_text(cleared.files)
                    );
                    if cleared.failed > 0 {
                        text.push_str(&format!(", {} could not be deleted", cleared.failed));
                        window.show_notification(&text, "error", 8.0);
                    } else {
                        window.notify(&text);
                    }
                    window.refresh_after_cache_clear(cache);
                }
                if let Some(done) = done {
                    done();
                }
        });
    }

    /// Shows thumbnails again in every window, as a clear took the ones they showed from the caches.
    fn refresh_after_cache_clear(&self, cache: Cache) {
        if !matches!(cache, Cache::Thumbnails | Cache::Frames | Cache::All) {
            return;
        }
        for window in self.app_windows() {
            window.imp().viewer.thumbnail_bar().refresh();
            if let Some(panel) = window.imp().playlist_panel.get() {
                panel.refresh();
            }
            for page in window.imp().tab_view.pages().iter::<adw::TabPage>().flatten() {
                if let Ok(browse) = page.child().downcast::<BrowseView>() {
                    browse.refresh_thumbnails();
                }
            }
        }
    }

    /// Says `text` over the window. Going through the playlist quickly stacks them, and the notification element's limit
    /// says how many show at once.
    fn announce_playlist(&self, text: &str) {
        self.messages().show(Message::notification(text));
    }

    /// Tells the user, and the terminal, what went wrong with a playlist file.
    fn report_playlist_problem(&self, problem: &str) {
        eprintln!("rsimgv: {problem}");
        self.notify_error(problem);
    }

    /// Makes the mouse buttons run what their Mouse settings say, and the scroll wheel over the viewer do what its
    /// settings say.
    fn bind_pointer(&self) {
        let buttons = gtk::GestureClick::new();
        buttons.set_button(0);
        buttons.connect_pressed({
            let weak = self.downgrade();
            move |gesture, presses, x, y| {
                let Some(window) = weak.upgrade() else { return };
                match gesture.current_button() {
                    button @ (1 | 2 | 3 | 8 | 9) => window.run_mouse_button(button, presses, x, y),
                    _ => {}
                }
            }
        });
        self.add_controller(buttons);

        let drag = gtk::GestureDrag::new();
        drag.set_button(gtk::gdk::BUTTON_PRIMARY);
        drag.connect_drag_update({
            let weak = self.downgrade();
            move |gesture, offset_x, offset_y| {
                let Some(window) = weak.upgrade() else { return };
                // A short press is a click, so the window only moves once the pointer has gone a few pixels.
                if offset_x.hypot(offset_y) < WINDOW_DRAG_DISTANCE || !window.may_drag_window(gesture) {
                    return;
                }
                gesture.set_state(gtk::EventSequenceState::Claimed);
                window.begin_window_drag(gesture);
            }
        });
        self.add_controller(drag);

        let wheel = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);
        wheel.connect_scroll({
            let weak = self.downgrade();
            move |controller, _, dy| {
                let Some(window) = weak.upgrade() else { return glib::Propagation::Proceed };
                window.scroll_viewer(dy, controller.current_event_state())
            }
        });
        self.imp().viewer.add_controller(wheel);
    }

    /// Whether `point` (in window coordinates) lies over the media viewer while it is open.
    fn over_viewer(&self, x: f64, y: f64) -> bool {
        self.viewer_is_open()
            && self
                .imp()
                .viewer
                .compute_bounds(self)
                .is_some_and(|bounds| bounds.contains_point(&gtk::graphene::Point::new(x as f32, y as f32)))
    }

    /// Runs what the mouse button `button` does, as the Mouse settings say. `presses` counts the presses in a row: an odd
    /// one is a click, and an even one is the second of a double-click. The left, middle and right buttons act only on
    /// the media frame itself, not the controls or anything else laid over it; the back and forward buttons act anywhere.
    /// `x` and `y` are where the press landed in the window.
    fn run_mouse_button(&self, button: u32, presses: i32, x: f64, y: f64) {
        let Some(settings) = self.imp().settings.get() else { return };
        let name = match button {
            1 => "left",
            2 => "middle",
            3 => "right",
            8 => "back",
            _ => "forward",
        };
        if button <= 3 {
            let viewer = &self.imp().viewer;
            // A press in the chapter list, or outside it to close it, is not a click on the video.
            if !self.over_viewer(x, y) || viewer.chapters_open() || !self.pick(x, y, gtk::PickFlags::DEFAULT).is_some_and(|widget| viewer.is_frame(&widget)) {
                return;
            }
        }
        let click = settings.string(&format!("mouse.{name}-click"));
        let double_click = settings.string(&format!("mouse.{name}-double-click"));
        // A click held back to see whether a second press follows is run now when another button is pressed, so it
        // is not lost; or dropped, when this is the second press that makes it a double-click.
        let held = PENDING_CLICK.with(|pending| pending.take());
        let second_press = presses % 2 == 0 && double_click != "none";
        if let Some(held) = held {
            if held.window.upgrade().as_ref() == Some(self) {
                held.source.remove();
                if held.button != button || !second_press {
                    self.run_mouse_action(&held.action, held.x, held.y);
                }
            } else {
                // Another window's held click (its window may even be gone, its timer still to come): it is put
                // back untouched, never run here with this press's window or coordinates.
                PENDING_CLICK.with(|pending| pending.replace(Some(held)));
            }
        }
        if second_press {
            self.run_mouse_action(&double_click, x, y);
        } else if double_click == "none" {
            // Nothing to wait for: with no double-click action, every press is a click.
            self.run_mouse_action(&click, x, y);
        } else {
            self.hold_click(button, click.to_string(), x, y);
        }
    }

    /// Holds the click of `button`, which runs `action`, until the time for a double-click has passed without a second
    /// press, so a double-click does not also run the click's action.
    fn hold_click(&self, button: u32, action: String, x: f64, y: f64) {
        let wait = gtk::Settings::default().map_or(400, |settings| settings.gtk_double_click_time());
        let weak = self.downgrade();
        let source = glib::timeout_add_local_once(std::time::Duration::from_millis(wait.max(0) as u64), move || {
            let window = weak.upgrade();
            // Only this window's own held click is taken (a held click whose window is gone, upgraded to none,
            // matches when this window is the gone one, and is simply dropped). Another window's held click in
            // the slot is left for its own timer, never run here.
            let ours = PENDING_CLICK.with(|pending| {
                pending.borrow().as_ref().is_some_and(|held| held.window.upgrade().as_ref() == window.as_ref())
            });
            if !ours {
                return;
            }
            // Taken first, so a press that comes later finds nothing left to remove.
            let Some(held) = PENDING_CLICK.with(|pending| pending.take()) else { return };
            if let Some(window) = window {
                window.run_mouse_action(&held.action, held.x, held.y);
            }
        });
        PENDING_CLICK.with(|pending| pending.replace(Some(HeldClick { button, action, x, y, source, window: self.downgrade() })));
    }

    /// Runs the mouse action `action`, one of the ids the Mouse settings choose from, or nothing for `none`. The actions
    /// on the video need the viewer open; `x` and `y` are where a context menu opens.
    fn run_mouse_action(&self, action: &str, x: f64, y: f64) {
        let viewing = self.viewer_is_open();
        let (name, call) = match action {
            "context-menu" => {
                if self.over_viewer(x, y) {
                    self.show_viewer_menu(x, y);
                }
                return;
            }
            "play-pause" if viewing => ("video.play-pause", Call::default()),
            "mute" if viewing => ("video.mute", Call::default()),
            "fullscreen" => ("win.toggle-fullscreen", Call::default()),
            "seek-back" if viewing => ("video.seek", Call { value: Some(-MOUSE_SEEK_SECONDS), ..Call::default() }),
            "seek-forward" if viewing => ("video.seek", Call { value: Some(MOUSE_SEEK_SECONDS), ..Call::default() }),
            "previous-chapter" if viewing => ("video.chapter", Call { target: Some("previous"), ..Call::default() }),
            "next-chapter" if viewing => ("video.chapter", Call { target: Some("next"), ..Call::default() }),
            "previous" | "next" if viewing => ("view.step", Call { target: Some(action), ..Call::default() }),
            // Browsing, the cursor moves instead.
            "previous" => ("cursor.move", Call { target: Some("left"), context: Some(Scope::Browse), ..Call::default() }),
            "next" => ("cursor.move", Call { target: Some("right"), context: Some(Scope::Browse), ..Call::default() }),
            "back" => ("nav.back", Call::default()),
            "forward" => ("nav.forward", Call::default()),
            "up" => ("nav.up", Call::default()),
            _ => return,
        };
        self.perform(name, call);
    }

    /// Shows the media viewer's context menu at (`x`, `y`) in the window, with the controls a click can reach.
    fn show_viewer_menu(&self, x: f64, y: f64) {
        let viewer = self.imp().viewer.clone();
        let popover = gtk::Popover::new();
        let items = gtk::Box::new(gtk::Orientation::Vertical, 0);
        for (label, action) in [("Play or Pause", "video.play-pause"), ("Toggle Mute", "video.mute"), ("Toggle Fullscreen", "win.toggle-fullscreen")] {
            let button = gtk::Button::with_label(label);
            button.add_css_class("flat");
            button.connect_clicked({
                let weak = self.downgrade();
                let popover = popover.downgrade();
                move |_| {
                    if let (Some(window), Some(popover)) = (weak.upgrade(), popover.upgrade()) {
                        popover.popdown();
                        window.perform(action, Call::default());
                    }
                }
            });
            items.append(&button);
        }
        popover.set_child(Some(&items));
        popover.set_parent(&viewer);
        popover.set_has_arrow(false);
        if let Some(point) = viewer.compute_point(self, &gtk::graphene::Point::new(x as f32, y as f32)) {
            popover.set_pointing_to(Some(&gtk::gdk::Rectangle::new(point.x() as i32, point.y() as i32, 1, 1)));
        }
        popover.connect_closed(|popover| popover.unparent());
        popover.popup();
    }

    /// Whether a drag held with `gesture` may move the window: it starts over the media viewer while the viewer is
    /// open and not editing a crop, the Mouse setting turns window dragging on, and any key it needs is held.
    fn may_drag_window(&self, gesture: &gtk::GestureDrag) -> bool {
        let Some(settings) = self.imp().settings.get() else { return false };
        if !settings.boolean("mouse.drag-window") {
            return false;
        }
        // The crop's edges are dragged with the same button, so the window must not take the drag from them.
        if self.imp().viewer.is_crop_editing() {
            return false;
        }
        let Some((x, y)) = gesture.start_point() else { return false };
        let modifier = modifier_mask(&settings.string("mouse.drag-window-modifier"));
        self.over_viewer(x, y) && gesture.current_event_state().contains(modifier)
    }

    /// Starts moving the window with the pointer held in `gesture`, which the compositor then carries on.
    fn begin_window_drag(&self, gesture: &gtk::GestureDrag) {
        let Some(toplevel) = self.surface().and_then(|surface| surface.downcast::<gtk::gdk::Toplevel>().ok()) else { return };
        let (Some(device), Some(event), Some((x, y))) = (gesture.device(), gesture.current_event(), gesture.start_point()) else {
            return;
        };
        toplevel.begin_move(&device, gesture.current_button() as i32, x, y, event.time());
    }

    /// Runs what the scroll wheel does over the viewer's picture or video, as the Mouse settings say, scaled by the
    /// scroll speed. `modifiers` are the keys held. Returns whether it used the scroll, so nothing else scrolls too.
    fn scroll_viewer(&self, dy: f64, modifiers: gtk::gdk::ModifierType) -> glib::Propagation {
        let Some(settings) = self.imp().settings.get() else { return glib::Propagation::Proceed };
        let viewer = &self.imp().viewer;
        let speed = f64::from(settings.int("mouse.scroll.speed")) / 100.0;
        // A trackpad sends small amounts, so a notch counts as at most one.
        let notch = dy.clamp(-1.0, 1.0);
        let used = if viewer.shows_video() {
            match settings.string("mouse.scroll.video").as_str() {
                "volume" => self.run_action("video.volume", Some(-notch * WHEEL_VOLUME_STEP * speed)),
                "seek" => self.run_action("video.seek", Some(-notch * WHEEL_SEEK_STEP * speed)),
                "chapter" if notch != 0.0 => self.run_action_with("video.chapter", None, Some(if notch < 0.0 { "previous" } else { "next" })),
                "step" => self.step_by_scroll(notch),
                _ => false,
            }
        } else {
            match settings.string("mouse.scroll.image").as_str() {
                "zoom" if modifiers.contains(modifier_mask(&settings.string("mouse.scroll.zoom-modifier"))) => {
                    self.zoom_by_scroll(notch * speed, settings.boolean("mouse.scroll.zoom-at-cursor"))
                }
                "step" => self.step_by_scroll(notch),
                _ => false,
            }
        };
        if used { glib::Propagation::Stop } else { glib::Propagation::Proceed }
    }

    /// Zooms the picture by `notches` of the scroll wheel, about the pointer or the centre. Always returns true, since the
    /// zoom uses the scroll.
    fn zoom_by_scroll(&self, notches: f64, at_pointer: bool) -> bool {
        self.imp().viewer.zoom_wheel(notches, at_pointer);
        true
    }

    /// Moves to the item before or after the viewer's, as a scroll up or down asks. Returns whether it moved.
    fn step_by_scroll(&self, notch: f64) -> bool {
        if notch == 0.0 {
            return false;
        }
        self.run_action_with("view.step", None, Some(if notch < 0.0 { "previous" } else { "next" }))
    }

    /// Runs the action `name` on this window, as a key binding would, passing `value` if the action takes one.
    /// Returns whether it ran.
    pub fn run_action(&self, name: &str, value: Option<f64>) -> bool {
        self.run_action_with(name, value, None)
    }

    /// Runs the action `name` on this window, as a key binding would, passing `value` if the action takes one and
    /// choosing `target` if it takes one. Returns whether it ran. It acts where the focus is.
    pub fn run_action_with(&self, name: &str, value: Option<f64>, target: Option<&str>) -> bool {
        self.run_action_in(name, Call { value, target, context: None })
    }

    /// Runs the action `name` as `call` asks. A name from the earlier catalogue runs the action it became, with the
    /// target and value that stand for it, in the context it had unless `call` names another. Returns whether it ran.
    pub fn run_action_in(&self, name: &str, call: Call) -> bool {
        match renamed_from(name) {
            Some(renamed) => self.perform(
                renamed.new,
                Call {
                    value: renamed.value.or(call.value),
                    target: renamed.target.or(call.target),
                    context: call.context.or(Some(renamed.old_context())),
                },
            ),
            None => self.perform(name, call),
        }
    }

    /// Changes the volume of the video shown, or of the application, by `delta`.
    fn adjust_volume(&self, delta: f64, target: VolumeTarget) {
        match target {
            VolumeTarget::Video => self.imp().viewer.adjust_volume(delta),
            VolumeTarget::Application => self.imp().viewer.adjust_app_volume(delta),
        }
    }

    /// Asks for a name for the folder shown, then bookmarks it.
    fn bookmark_current_folder(&self) {
        let Some(path) = self.current_path() else { return };
        self.ask_bookmark_name("Bookmark Folder", path);
    }

    /// Asks for a name for the bookmark of `path`, then saves it. The name offered is the bookmark's own, or else the
    /// folder's.
    fn ask_bookmark_name(&self, heading: &str, path: Location) {
        let dialog = adw::AlertDialog::new(Some(heading), Some(&path.display().to_string()));
        adw::prelude::AlertDialogExt::add_response(&dialog, "cancel", "Cancel");
        adw::prelude::AlertDialogExt::add_response(&dialog, "save", "Save");
        adw::prelude::AlertDialogExt::set_response_appearance(&dialog, "save", adw::ResponseAppearance::Suggested);
        adw::prelude::AlertDialogExt::set_default_response(&dialog, Some("save"));
        adw::prelude::AlertDialogExt::set_close_response(&dialog, "cancel");

        let entry = gtk::Entry::new();
        let current = bookmarks::with(|list| list.iter().find(|bookmark| bookmark.path == path).map(|bookmark| bookmark.name.clone()));
        entry.set_text(&current.unwrap_or_else(|| bookmarks::default_name(&path)));
        entry.set_activates_default(true);
        adw::prelude::AlertDialogExt::set_extra_child(&dialog, Some(&entry));

        let weak = self.downgrade();
        adw::prelude::AlertDialogExt::connect_response(&dialog, None, move |_, response| {
            if response != "save" {
                return;
            }
            let typed = entry.text().trim().to_owned();
            let name = if typed.is_empty() { bookmarks::default_name(&path) } else { typed };
            bookmarks::with(|list| bookmarks::add(list, path.clone(), name));
            if let Some(window) = weak.upgrade() {
                window.bookmarks_changed();
            }
        });
        adw::prelude::AdwDialogExt::present(&dialog, Some(self));
    }

    /// Saves the bookmarks and shows them in the sidebar.
    fn bookmarks_changed(&self) {
        if let Err(err) = bookmarks::save() {
            eprintln!("rsimgv: could not save bookmarks: {err}");
        }
        self.refresh_bookmarks();
    }

    /// Shows the bookmarks in the sidebar, in their saved order.
    fn refresh_bookmarks(&self) {
        let list = &self.imp().bookmarks_list;
        list.remove_all();
        let saved: Vec<Bookmark> = bookmarks::with(|bookmarks| bookmarks.clone());
        for bookmark in saved {
            list.append(&self.bookmark_row(&bookmark));
        }
        self.sync_bookmark_selection();
    }

    /// Lists the places to browse in the sidebar, and keeps the list as volumes are mounted and unmounted.
    fn watch_locations(&self) {
        self.imp().locations_list.connect_row_activated({
            let weak = self.downgrade();
            move |_, row| {
                let Some(window) = weak.upgrade() else { return };
                let location = window.imp().locations.borrow().get(row.index() as usize).cloned();
                if let Some(location) = location {
                    window.go_to(&location);
                }
            }
        });
        let volumes = gio::VolumeMonitor::get();
        let refresh = |window: &glib::WeakRef<Window>| {
            if let Some(window) = window.upgrade() {
                window.refresh_locations();
            }
        };
        let weak = self.downgrade();
        volumes.connect_mount_added(move |_, _| refresh(&weak));
        let weak = self.downgrade();
        volumes.connect_mount_changed(move |_, _| refresh(&weak));
        let weak = self.downgrade();
        volumes.connect_mount_removed(move |_, _| refresh(&weak));
        self.refresh_locations();
    }

    /// Shows the mounted volumes and the places plugins offer in the sidebar. The section is hidden when there are none.
    pub fn refresh_locations(&self) {
        let imp = self.imp();
        let offered = vfs::mounts()
            .into_iter()
            .map(|mount| (mount.label, mount.icon.unwrap_or_else(|| "folder-remote-symbolic".to_owned()), mount.root));
        let mounted = gio::VolumeMonitor::get().mounts().into_iter().filter(|mount| !mount.is_shadowed()).filter_map(|mount| {
            let location = vfs::from_gio(&mount.root())?;
            Some((mount.name().to_string(), mount.symbolic_icon(), location))
        });

        let list = &imp.locations_list;
        list.remove_all();
        let mut locations = Vec::new();
        let rows = mounted
            .map(|(name, icon, location)| (name, gtk::Image::from_gicon(&icon), location))
            .chain(offered.map(|(name, icon, location)| (name, gtk::Image::from_icon_name(&icon), location)));
        for (name, icon, location) in rows {
            let content = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            content.append(&icon);
            let label = gtk::Label::new(Some(&name));
            label.set_xalign(0.0);
            label.set_ellipsize(gtk::pango::EllipsizeMode::End);
            content.append(&label);
            let row = gtk::ListBoxRow::new();
            row.set_child(Some(&content));
            row.set_tooltip_text(Some(&location.display()));
            list.append(&row);
            locations.push(location);
        }
        imp.locations_expander.set_visible(!locations.is_empty());
        imp.locations.replace(locations);
    }

    /// What `location` is, mounting the place it is on first if that has to be done.
    async fn stat_mounting(&self, location: &Location) -> Result<vfs::Metadata, vfs::VfsError> {
        match vfs::stat(location).await {
            Err(vfs::VfsError::NotMounted) => {
                vfs::mount(location, Some(self.upcast_ref()))
                    .await
                    // A prompt the user dismissed has already said so.
                    .map_err(|err| match err.kind::<gio::IOErrorEnum>() {
                        Some(gio::IOErrorEnum::FailedHandled) => vfs::VfsError::Cancelled,
                        _ => vfs::VfsError::from(err),
                    })?;
                vfs::stat(location).await
            }
            other => other,
        }
    }

    /// Reports that `location` could not be opened, unless that was the user's own doing.
    fn report_unopened(&self, location: &Location, err: &vfs::VfsError) {
        if *err != vfs::VfsError::Cancelled {
            self.notify_error(&format!("Could not open {}: {err}", location.display()));
        }
    }

    /// Opens a place picked from the sidebar: a local folder at once, and anything else once it has been looked at,
    /// and mounted if need be.
    fn go_to(&self, location: &Location) {
        if location.is_local() {
            self.navigate(location);
        } else {
            self.open_location(location, Destination::CurrentTab, false);
        }
    }

    /// Mounts the place the folder shown is on, if it is not mounted, and lists the folder once it is. This covers the
    /// ways to a folder that do not look at it first, such as the history and the tabs of an earlier visit.
    fn mount_shown(&self, location: &Location) {
        if location.is_local() {
            return;
        }
        let (weak, location) = (self.downgrade(), location.clone());
        glib::spawn_future_local(async move {
            if !matches!(vfs::stat(&location).await, Err(vfs::VfsError::NotMounted)) {
                return;
            }
            let Some(window) = weak.upgrade() else { return };
            match window.stat_mounting(&location).await {
                Ok(_) => {
                    if let Some(browse) = window.active_browse().filter(|browse| browse.path().as_ref() == Some(&location)) {
                        browse.set_path(&location);
                        window.imp().tree.reveal_path(&location);
                    }
                }
                Err(err) => window.report_unopened(&location, &err),
            }
        });
    }

    /// Highlights the bookmark of the folder shown, if it has one.
    fn sync_bookmark_selection(&self) {
        let list = &self.imp().bookmarks_list;
        let current = self.current_path();
        let position = bookmarks::with(|bookmarks| bookmarks.iter().position(|bookmark| Some(&bookmark.path) == current.as_ref()));
        let row = position.and_then(|position| list.row_at_index(position as i32));
        list.select_row(row.as_ref());
    }

    /// Moves the bookmark at `from` to position `to`, and saves the bookmarks.
    fn move_bookmark(&self, from: usize, to: usize) {
        bookmarks::with(|list| bookmarks::move_to(list, from, to));
        self.bookmarks_changed();
    }

    /// A row of the bookmarks list. A click opens the folder, a middle-click opens it in a new tab, and a right-click
    /// shows a menu. Dragging the row onto another reorders the list.
    fn bookmark_row(&self, bookmark: &Bookmark) -> gtk::ListBoxRow {
        let content = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        content.append(&gtk::Image::from_icon_name(bookmark_icon(&bookmark.path)));
        let label = gtk::Label::new(Some(&bookmark.name));
        label.set_xalign(0.0);
        label.set_hexpand(true);
        label.set_ellipsize(gtk::pango::EllipsizeMode::End);
        content.append(&label);

        let remove = gtk::Button::from_icon_name("window-close-symbolic");
        remove.set_tooltip_text(Some("Remove bookmark"));
        remove.add_css_class("flat");
        remove.add_css_class("rsimgv-bookmark-remove");
        remove.set_focus_on_click(false);
        remove.set_valign(gtk::Align::Center);
        let weak = self.downgrade();
        let path = bookmark.path.clone();
        remove.connect_clicked(move |_| {
            if let Some(window) = weak.upgrade() {
                window.remove_bookmark(&path);
            }
        });
        content.append(&remove);

        let row = gtk::ListBoxRow::new();
        row.set_child(Some(&content));
        row.set_tooltip_text(Some(&bookmark.path.display().to_string()));

        let menu = gtk::GestureClick::new();
        menu.set_button(gdk::BUTTON_SECONDARY);
        let weak = self.downgrade();
        let path = bookmark.path.clone();
        menu.connect_pressed(move |gesture, _, x, y| {
            if let (Some(window), Some(row)) = (weak.upgrade(), gesture.widget()) {
                window.show_bookmark_menu(&row, &path, x, y);
            }
        });
        row.add_controller(menu);

        let middle = gtk::GestureClick::new();
        middle.set_button(gdk::BUTTON_MIDDLE);
        let weak = self.downgrade();
        let path = bookmark.path.clone();
        middle.connect_pressed(move |_, _, _, _| {
            if let Some(window) = weak.upgrade().filter(|_| crate::fs::known_dir(&path) != Some(false)) {
                window.open_background_tab(&path);
            }
        });
        row.add_controller(middle);

        let drag = gtk::DragSource::new();
        drag.set_actions(gdk::DragAction::MOVE);
        drag.connect_prepare(|drag, _, _| {
            let row = drag.widget().and_downcast::<gtk::ListBoxRow>()?;
            Some(gdk::ContentProvider::for_value(&row.index().to_value()))
        });
        drag.connect_drag_begin(|drag, _| {
            if let Some(row) = drag.widget() {
                drag.set_icon(Some(&gtk::WidgetPaintable::new(Some(&row))), 0, 0);
            }
        });
        row.add_controller(drag);

        let drop = gtk::DropTarget::new(i32::static_type(), gdk::DragAction::MOVE);
        let weak = self.downgrade();
        drop.connect_drop(move |drop, value, _, _| {
            let (Some(row), Ok(from)) = (drop.widget().and_downcast::<gtk::ListBoxRow>(), value.get::<i32>()) else {
                return false;
            };
            let to = row.index();
            let weak = weak.clone();
            // Moving a bookmark rebuilds the rows, which must outlast the drop being handled.
            glib::idle_add_local_once(move || {
                if let Some(window) = weak.upgrade() {
                    window.move_bookmark(from as usize, to as usize);
                }
            });
            true
        });
        row.add_controller(drop);
        row
    }

    /// Opens `location` as `open_path` does, asking its provider what it is first if it is not local. Returns `false`
    /// if it is a local path with nothing there; anything else is reported once the answer comes.
    pub fn open_location(&self, location: &Location, destination: Destination, select_item: bool) -> bool {
        if location.is_local() {
            return self.open_path(location, destination, select_item);
        }
        let (weak, location) = (self.downgrade(), location.clone());
        glib::spawn_future_local(async move {
            let Some(window) = weak.upgrade() else { return };
            match window.stat_mounting(&location).await {
                Ok(file) => {
                    window.open_known(&location, file.is_dir(), destination, select_item);
                }
                Err(err) => window.report_unopened(&location, &err),
            }
        });
        true
    }

    /// Opens `path` from the command line, as `destination` says. A folder is shown in its tab, or navigated
    /// to. A file is shown with its folder, and selected there, and a picture or video also opens in the viewer
    /// when its tab is the one shown. A file that opens as a folder is shown as one. With `select_item`, `path` is
    /// never opened: its containing folder is shown with `path` selected, whether `path` is a file or a folder.
    /// Returns `false`, opening nothing, if `path` is neither.
    pub fn open_path(&self, path: &Location, destination: Destination, select_item: bool) -> bool {
        match crate::fs::known_dir(path) {
            Some(is_dir) => self.open_known(path, is_dir, destination, select_item),
            None if path.is_local() => false,
            None => self.open_location(path, destination, select_item),
        }
    }

    /// `open_path`, for a file or folder already known to be there.
    fn open_known(&self, path: &Location, is_dir: bool, destination: Destination, select_item: bool) -> bool {
        let inside = (!is_dir && !select_item).then(|| crate::fs::container_of(path)).flatten();
        let (path, is_dir) = match &inside {
            Some(inside) => (inside, true),
            None => (path, is_dir),
        };
        let (folder, file, open) = if select_item {
            (path.parent(), Some(path), false)
        } else if is_dir {
            (Some(path.clone()), None, false)
        } else {
            (path.parent(), Some(path), true)
        };
        let Some(folder) = folder else { return false };
        let (current, activate) = match destination {
            Destination::CurrentTab if self.imp().tab_view.n_pages() > 0 => (true, true),
            Destination::CurrentTab => (false, true),
            Destination::NewTab { activate } => (false, activate),
        };
        let open = open && activate;
        if !current {
            let id = self.open_tab_at(&folder, activate);
            if let Some(file) = file {
                let Some(browse) = self.page_for_tab(id).and_then(|page| page.child().downcast::<BrowseView>().ok())
                else {
                    return false;
                };
                self.show_file_once_listed(&browse, file, open);
            }
            return true;
        }
        let Some(file) = file else { return self.navigate(&folder) };
        let Some(browse) = self.active_browse() else { return false };
        if self.current_path().as_ref() == Some(&folder) {
            self.show_file_in(&browse, file, open);
            return true;
        }
        self.show_file_once_listed(&browse, file, open);
        if self.navigate(&folder) {
            return true;
        }
        browse.clear_pending();
        false
    }

    /// Opens the default folder, the one a new window starts in, in a new tab that is activated.
    pub fn open_new_tab_at_default(&self) {
        if let Some(settings) = self.imp().settings.get() {
            self.open_tab(&start_location(settings));
        }
    }

    /// Shows the file `path` in `browse` once its folder has listed: in the viewer if `open` is set and it is a
    /// picture or video, and otherwise selected.
    fn show_file_once_listed(&self, browse: &BrowseView, path: &Location, open: bool) {
        let file = path.clone();
        let weak = self.downgrade();
        let folder = path.parent().unwrap_or_else(|| path.clone());
        browse.set_pending(&folder, move |view| {
            if let Some(window) = weak.upgrade() {
                window.show_file_in(view, &file, open);
            }
        });
    }

    /// Shows a file dropped on the viewer: in the viewer, in the active tab's folder. A file in another folder
    /// first browses to its folder, and is shown once that has listed.
    fn open_dropped_file(&self, path: &Location) {
        let Some(browse) = self.active_browse() else { return };
        let Some(folder) = path.parent() else { return };
        if browse.path().as_ref() == Some(&folder) {
            self.open_viewer(&browse, path);
        } else {
            self.navigate(&folder);
            self.show_file_once_listed(&browse, path, true);
        }
    }

    /// Shows the file `path` in `browse`: in the viewer if `open` is set and it is a picture or video, and
    /// otherwise selected.
    fn show_file_in(&self, browse: &BrowseView, path: &Location, open: bool) {
        if open && browse.media_paths().iter().any(|listed| listed == path) {
            self.open_viewer(browse, path);
        } else {
            browse.select_named(&path.to_stored());
        }
    }

    /// Opens a folder the user picks.
    fn open_folder(&self) {
        let dialog = gtk::FileDialog::builder().title("Open Folder").build();
        let weak = self.downgrade();
        dialog.select_folder(Some(self), None::<&gio::Cancellable>, move |result| {
            let Some(path) = result.ok().and_then(|folder| vfs::from_gio(&folder)) else { return };
            if let Some(window) = weak.upgrade() {
                window.navigate(&path);
            }
        });
    }

    /// Flips a boolean setting.
    fn toggle_setting(&self, key: &str) {
        if let Some(settings) = self.imp().settings.get() {
            // The keys are in the schema, so the write cannot fail.
            let _ = settings.set_boolean(key, !settings.boolean(key));
        }
    }

    /// Has the slideshow show the items in a random order, or in order again, and says so over the window.
    fn toggle_slideshow_shuffle(&self) {
        let Some(settings) = self.imp().settings.get() else { return };
        let on = !settings.boolean("viewer.slideshow-shuffle");
        let _ = settings.set_boolean("viewer.slideshow-shuffle", on);
        self.notify(if on { "Slideshow shuffle on" } else { "Slideshow shuffle off" });
    }

    /// Turns crop detection on or off, and says so over the window.
    fn toggle_crop(&self) {
        let Some(settings) = self.imp().settings.get() else { return };
        let on = !settings.boolean("video.crop.enabled");
        let _ = settings.set_boolean("video.crop.enabled", on);
        self.notify(if on { "Crop on" } else { "Crop off" });
    }

    /// Cycles the shape the video is cropped to through auto and the standard aspect ratios.
    fn cycle_crop_ratio(&self, direction: &str) {
        const RATIOS: [&str; 8] = ["auto", "4:3", "16:9", "9:16", "1:1", "3:2", "2:3", "21:9"];
        let Some(settings) = self.imp().settings.get() else { return };
        let current = settings.string("video.crop.ratio");
        let index = RATIOS.iter().position(|ratio| *ratio == current.as_str()).unwrap_or(0);
        let next = match direction {
            "reset" => RATIOS[0],
            "backward" => RATIOS[(index + RATIOS.len() - 1) % RATIOS.len()],
            _ => RATIOS[(index + 1) % RATIOS.len()],
        };
        let _ = settings.set_string("video.crop.ratio", next);
        self.notify(&format!("Crop shape: {next}"));
    }

    /// Sets the output aspect ratio of the video shown, or gives it its own back, and says so over the window.
    fn set_video_aspect(&self, aspect: &str) {
        let aspect = self.imp().viewer.set_aspect(aspect);
        self.notify(&format!("Aspect: {aspect}"));
    }

    /// Cycles the output aspect ratio of the video shown, and says the new ratio over the window.
    fn cycle_video_aspect(&self, direction: &str) {
        let aspect = self.imp().viewer.cycle_aspect(direction);
        self.notify(&format!("Aspect: {aspect}"));
    }

    /// Shows remote titles in place of file names, or file names again.
    fn toggle_remote_titles(&self) {
        if let Some(settings) = self.imp().settings.get() {
            let on = !settings.boolean("browse.remote-titles");
            let _ = settings.set_boolean("browse.remote-titles", on);
            self.notify(if on { "Remote titles on" } else { "Remote titles off" });
        }
    }

    /// Shows the browse items' filenames, or hides them.
    fn toggle_filename(&self) {
        if let Some(settings) = self.imp().settings.get() {
            let shown = settings.string("browse.filename-display") != "off";
            let _ = settings.set_string("browse.filename-display", if shown { "off" } else { "ellipsized" });
        }
    }

    /// Shows the browse items' information, or hides it.
    fn toggle_item_info(&self) {
        if let Some(settings) = self.imp().settings.get() {
            let shown = settings.string("browse.info.layout") != "disabled";
            let _ = settings.set_string("browse.info.layout", if shown { "disabled" } else { "inline" });
        }
    }

    /// Makes the browse items larger or smaller by `delta` pixels, within the setting's range.
    fn resize_items(&self, delta: i32) {
        if let Some(settings) = self.imp().settings.get() {
            let size = (settings.int("browse.item-size") + delta).clamp(ITEM_SIZE_MIN, ITEM_SIZE_MAX);
            let _ = settings.set_int("browse.item-size", size);
        }
    }

    /// Puts the browse items back to their default size.
    fn reset_item_size(&self) {
        if let Some(settings) = self.imp().settings.get() {
            settings.reset("browse.item-size");
        }
    }

    /// Runs `f` on the browse view of the selected tab, if it has focus. Browse keys only apply to the
    /// list, so the folder tree keeps its own arrow keys.
    fn with_browse(&self, f: impl FnOnce(&BrowseView)) {
        if let Some(view) = self.active_browse() {
            f(&view);
        }
    }

    /// The scopes a key press can be bound in right now: the browse context while the media viewer is closed,
    /// and while it is open, the video or image context for the item it shows, plus the viewer's own actions.
    /// The playlist or folder tree context is added while that has the focus. Global applies everywhere and is not listed.
    pub(super) fn active_scopes(&self) -> Vec<Scope> {
        let imp = self.imp();
        let mut scopes = if !imp.viewer_open.get() {
            vec![Scope::Browse]
        } else {
            let media = if imp.viewer.shows_video() { Scope::Video } else { Scope::Image };
            let mut scopes = vec![Scope::View, media];
            if imp.viewer.is_editing_image() {
                scopes.push(Scope::ImageEditor);
            }
            scopes
        };
        if imp.playlist_panel.get().is_some_and(PlaylistPanel::has_focus) {
            scopes.push(Scope::Playlist);
        }
        if self.focus_is_within(&*imp.tree) {
            scopes.push(Scope::Tree);
        }
        scopes
    }

    /// Whether the media viewer is open.
    /// The media the viewer shows, at its own size, while it is open.
    pub fn viewer_screenshot(&self) -> Option<gdk::Texture> {
        if !self.viewer_is_open() {
            return None;
        }
        self.imp().viewer.screenshot()
    }

    /// The media the viewer shows whole, at its own size and with none of the viewer's filters applied, while
    /// it is open. See the viewer's screenshot_full.
    pub fn viewer_screenshot_full(&self) -> Option<gdk::Texture> {
        if !self.viewer_is_open() {
            return None;
        }
        self.imp().viewer.screenshot_full()
    }

    /// The video the viewer shows at its own size, turned upright and before any crop, while it is open.
    pub fn viewer_source_size(&self) -> Option<(i32, i32)> {
        if !self.viewer_is_open() {
            return None;
        }
        self.imp().viewer.video_source_size()
    }

    /// Crops the video the viewer shows to exactly rect, holding and keeping the crop. Whether a video was shown.
    pub fn viewer_set_crop_bounds(&self, rect: crate::mpv::CropRect) -> bool {
        if !self.viewer_is_open() {
            return false;
        }
        self.imp().viewer.set_crop_bounds(rect)
    }

    /// Captures the video the viewer shows at each of `timestamps` (microseconds from its start) on a
    /// temporary preview stream, leaving the video shown undisturbed. Each capture is the frame and the
    /// position it is at, or `None` where no frame could be captured. `None` when the viewer is closed or
    /// shows no video played by mpv.
    pub fn viewer_screenshots_at(&self, timestamps: &[i64]) -> Option<Vec<Option<(gtk::gdk::Texture, Option<i64>)>>> {
        if !self.viewer_is_open() {
            return None;
        }
        self.imp().viewer.screenshots_at(timestamps)
    }

    /// Writes the viewer's picture or video frame as a new PNG in the screenshot folder, with the name the
    /// screenshot template makes, and returns the path it was written to.
    fn write_screenshot(&self) -> Result<std::path::PathBuf, String> {
        use crate::services::screenshot;
        let (Some(texture), Some(item)) = (self.viewer_screenshot(), self.viewer_item()) else {
            return Err("There is no picture or video frame to save".to_owned());
        };
        let settings = crate::settings::app_settings();
        let name = item.path.file_name().map(|name| std::path::Path::new(&name).file_stem().unwrap_or(&name).to_string_lossy().into_owned()).unwrap_or_default();
        let now = glib::DateTime::now_local().map_err(|_| "Cannot save the screenshot: the local time is unavailable".to_owned())?;
        let stem = screenshot::file_stem(&settings.string("screenshot.filename"), &name, &now);
        let folder = screenshot::folder(&settings.string("screenshot.directory"));
        let path = screenshot::free_path(&folder, &stem);
        std::fs::create_dir_all(&folder)
            .and_then(|()| std::fs::write(&path, texture.save_to_png_bytes()))
            .map_err(|err| format!("Cannot save the screenshot to {}: {err}", path.display()))?;
        Ok(path)
    }

    /// Says that the screenshot was saved to the file at `path`, on a second line kept to one line.
    fn notify_screenshot_saved(&self, path: &std::path::Path) {
        let detail = path.display().to_string();
        self.messages().show(Message::notification("Saved screenshot to file:").detail(detail));
    }

    /// Saves the viewer's picture or video frame as a PNG in the screenshot folder, and says where it went.
    fn save_screenshot(&self) {
        match self.write_screenshot() {
            Ok(path) => self.notify_screenshot_saved(&path),
            Err(err) => self.notify_error(&err),
        }
    }

    /// Copies the viewer's picture or video frame to the clipboard as an image.
    fn copy_screenshot(&self) {
        let Some(texture) = self.viewer_screenshot() else {
            self.notify_error("There is no picture or video frame to copy");
            return;
        };
        self.clipboard().set_texture(&texture);
        self.notify("Saved screenshot to clipboard");
    }

    /// Saves the viewer's picture or video frame as a PNG in the screenshot folder and opens it in a new tab.
    fn open_screenshot_in_new_tab(&self) {
        match self.write_screenshot() {
            Ok(path) => {
                if !self.open_path(&Location::local(&path), Destination::NewTab { activate: true }, false) {
                    self.notify_error(&format!("Cannot open the screenshot {}", path.display()));
                    return;
                }
                self.notify_screenshot_saved(&path);
            }
            Err(err) => self.notify_error(&err),
        }
    }

    /// The item the viewer shows, while the viewer is open. See `MediaViewer::shown_item`.
    pub fn viewer_item(&self) -> Option<ShownItem> {
        if !self.viewer_is_open() {
            return None;
        }
        self.imp().viewer.shown_item()
    }

    /// Switches the picture between its original and its upscaled copy, and says which is shown.
    fn toggle_upscaled(&self) {
        let text = match self.imp().viewer.toggle_upscaled() {
            Some(true) => "Showing the upscaled picture",
            Some(false) => "Showing the original picture",
            None => "This picture has no upscaled copy",
        };
        self.messages().show(Message::notification(text));
    }

    /// Starts or ends showing the upscaled picture beside its original, and says which.
    fn compare_upscaled(&self) {
        let text = match self.imp().viewer.toggle_compare() {
            Some(true) => "Comparing: original on the left, upscaled on the right. Drag the divider.",
            Some(false) => "Comparison ended",
            None => "This picture has no upscaled copy",
        };
        self.messages().show(Message::notification(text));
    }

    /// Shows the viewer's picture again, so that a copy made since it was shown is picked up.
    pub fn reload_viewer(&self) {
        if self.viewer_is_open() {
            self.imp().viewer.reload();
        }
    }

    /// Shows what another system now says of the file at `location` everywhere it is shown: its title, tags,
    /// performers and rating in the browse views, its title in the playlist and thumbnail bar, and all of the
    /// item shown in the viewer, filled in again from the file system.
    pub fn metadata_refreshed(
        &self,
        location: &Location,
        title: Option<String>,
        tags: Vec<String>,
        performers: Vec<String>,
        rating: Option<u8>,
    ) {
        let title = title.map(|title| title.trim().to_owned()).filter(|title| !title.is_empty());
        vfs::set_cached_remote_title(location, title.clone());
        if let Some(store) = crate::storage::remote_info::RemoteInfo::shared() {
            store.put(location, true, title.as_deref(), &tags, &performers, rating);
        }
        if let Some(entry) = crate::fs::FileStore::shared().peek(location) {
            entry.set_title(title.clone());
            entry.set_tags(tags.clone());
            entry.set_performers(performers.clone());
            entry.set_rating(rating);
        }
        for window in self.app_windows() {
            for page in window.imp().tab_view.pages().iter::<adw::TabPage>().flatten() {
                if let Ok(browse) = page.child().downcast::<BrowseView>() {
                    browse.set_entry_title(location, title.clone());
                    browse.set_entry_tags(location, tags.clone());
                    browse.set_entry_performers(location, performers.clone());
                    browse.set_entry_rating(location, rating);
                    browse.refresh_favourites();
                }
            }
            window.imp().viewer.thumbnail_bar().refresh();
            if let Some(panel) = window.imp().playlist_panel.get() {
                panel.refresh();
            }
            window.imp().viewer.refresh_item_status();
        }
    }

    /// Goes to an absolute position in the video the viewer shows, 'micros' from its start, and gives where
    /// it lands; 'None' when the viewer is closed or shows a picture.
    pub fn seek_viewer_to(&self, micros: i64) -> Option<i64> {
        if !self.viewer_is_open() {
            return None;
        }
        self.imp().viewer.seek_to(micros)
    }

    /// The overlay that shows messages over the window.
    pub fn messages(&self) -> &MessageOverlay {
        self.imp().messages.get_or_init(|| MessageOverlay::new(&self.imp().message_layer))
    }

    /// Shows the notification element being edited, if that is what is, by a sample notification that looks as it is
    /// set, and goes back to the saved look when the edit ends.
    fn preview_messages(&self) {
        let Some(settings) = self.imp().settings.get() else { return };
        let messages = self.messages();
        let previous = self.imp().message_preview.take();
        if let Some(previous) = previous {
            messages.dismiss(previous);
        }
        match super::media_overlay::preview().filter(|preview| preview.element.kind == crate::overlay::Kind::Messages) {
            Some(preview) => {
                let mut element = preview.element;
                element.enabled = true;
                messages.configure(Some(&element));
                let sample = messages.show(Message::persistent("A notification looks like this").dismissible(false));
                self.imp().message_preview.set(Some(sample));
            }
            // Only a sample that was up has changed the look, so only then does it go back.
            None if previous.is_some() => {
                let layout = super::media_overlay::layout_from_settings(settings);
                messages.configure(layout.elements.iter().find(|element| element.kind == crate::overlay::Kind::Messages));
            }
            None => {}
        }
    }

    /// Shows `text` over the window for a few seconds.
    pub fn notify(&self, text: &str) {
        self.messages().show(Message::notification(text));
    }

    /// Shows the list of the keybindings in force where the user is, or hides it.
    fn toggle_keybinds_overlay(&self) {
        let overlay = self.imp().keybinds.get_or_init(|| KeybindsOverlay::new(&self.keybinds_host()));
        if overlay.is_shown() {
            overlay.hide();
        } else {
            overlay.move_to(&self.keybinds_host());
            overlay.show(&self.active_scopes());
        }
    }

    /// The overlay the keybindings list sits over: the picture of the viewer while it is open, so the list stays within
    /// it, or the whole window otherwise.
    fn keybinds_host(&self) -> gtk::Overlay {
        let imp = self.imp();
        if self.viewer_is_open() { imp.viewer.overlay() } else { (*imp.message_layer).clone() }
    }

    /// Tells every browser whether the viewer is open over it, so its items are not counted as on screen.
    fn cover_browsers(&self, covered: bool) {
        let tabs = &self.imp().tab_view;
        for index in 0..tabs.n_pages() {
            if let Ok(view) = tabs.nth_page(index).child().downcast::<BrowseView>() {
                view.set_covered(covered);
            }
        }
    }

    /// Puts the notifications over the viewer's frame while the viewer is open, so they stay clear of the status bar,
    /// the playlist and the thumbnail bar, and over the whole window otherwise.
    fn refresh_message_host(&self) {
        self.messages().move_to(&self.keybinds_host());
    }

    /// Makes the list of keybindings, if it is up, the ones in force now, as the viewer opened or closed or showed
    /// another kind of item.
    fn refresh_keybinds_overlay(&self) {
        if let Some(overlay) = self.imp().keybinds.get().filter(|overlay| overlay.is_shown()) {
            overlay.move_to(&self.keybinds_host());
            overlay.rebuild(&self.active_scopes());
        }
    }

    /// Shows `message` over the window as a notification of `level`, one of `NOTIFICATION_LEVELS` (an unknown one is
    /// `info`), for `seconds`.
    pub fn show_notification(&self, message: &str, level: &str, seconds: f64) -> MessageId {
        let seconds = if seconds.is_finite() { seconds.clamp(0.1, MAX_NOTIFICATION_SECONDS) } else { DEFAULT_NOTIFICATION_SECONDS };
        let level = Level::from_name(level).unwrap_or_default();
        self.messages().show(Message::notification(message).level(level).lasting(std::time::Duration::from_secs_f64(seconds)))
    }

    /// Tells over the window that the viewer changed to `folder`, naming it.
    fn announce_folder(&self, folder: &Location) {
        let name = folder.file_name().map_or_else(|| folder.display().to_string(), |name| name.to_string_lossy().into_owned());
        self.messages().show(Message::notification(format!("Changed to \"{name}\"")));
    }

    /// Shows `text` over the window for a few seconds, as something that went wrong.
    pub fn notify_error(&self, text: &str) {
        self.messages().show(Message::notification(text).level(Level::Error));
    }

    /// The item a script is run on: the one the viewer shows, or while browsing, the one under the cursor. An item in
    /// the favourites folder is the file it stands for.
    fn script_target(&self) -> Option<Location> {
        let location = match self.viewer_item() {
            Some(item) => item.path,
            None => self.active_browse()?.selected_location()?,
        };
        Some(crate::vfs::favourite_target(&location))
    }

    /// Runs the script called `name` on the item in front of the user. A script that waits is followed to its end,
    /// and the folder is listed again then, as the script may have changed what is in it. Problems are printed.
    pub fn run_script(&self, name: &str) {
        self.run_script_on(name, self.script_target());
    }

    /// Runs the script called `name` on `target`, the item it runs on if it uses one. Otherwise as `run_script`.
    pub fn run_script_on(&self, name: &str, target: Option<Location>) {
        let Some(settings) = self.imp().settings.get() else { return };
        let Some(script) = crate::services::scripts::find_script(settings, name) else {
            self.report_script_problem(&format!("There is no script called {name}"));
            return;
        };
        if script.uses_file() && target.is_none() {
            self.report_script_problem(&format!("{name} needs an item to run on, and none is selected"));
            return;
        }
        let target = target.filter(|_| script.uses_file());
        let values = target.as_ref().map(|target| self.script_values(target)).unwrap_or_default();
        match target {
            // A script is given a path, so a file without one is copied to the cache first.
            Some(target) if !target.is_local() => {
                let (weak, name) = (self.downgrade(), name.to_owned());
                glib::spawn_future_local(async move {
                    let copy = vfs::local_copy(&target, &vfs::Cancel::new()).await;
                    let Some(window) = weak.upgrade() else { return };
                    match copy {
                        Ok(path) => window.start_script(&name, script, Some(&path), &values),
                        Err(err) => window.report_script_problem(&format!("Could not run {name}: {err}")),
                    }
                });
            }
            target => self.start_script(name, script, target.as_ref().and_then(Location::as_local_path), &values),
        }
    }

    /// The parameters a script can use that are not found in the item's path, for the item at `target`: what the
    /// history and the favourites hold of it, and what the viewer shows of it, if it is the item the viewer shows.
    /// One with no value is empty.
    fn script_values(&self, target: &Location) -> Vec<(&'static str, String)> {
        let history = crate::storage::watch_history::WatchHistory::shared();
        let rating = history.as_ref().and_then(|history| history.rating_at(target).ok().flatten());
        let (views, watched) = history.as_ref().and_then(|history| history.totals_at(target).ok().flatten()).unwrap_or((0, 0.0));
        let favourite = crate::storage::favourites::is_favourite(target);
        let shown = self.viewer_item().filter(|item| &item.path == target);
        let number = |value: Option<f64>| value.map(|value| format!("{value:.3}").trim_end_matches('0').trim_end_matches('.').to_owned()).unwrap_or_default();
        let playback = shown.as_ref().and_then(|item| item.playback.as_ref());
        vec![
            ("rating", rating.map(|rating| rating.to_string()).unwrap_or_default()),
            ("favourite", if favourite { "1" } else { "0" }.to_owned()),
            ("views", views.to_string()),
            ("watched", format!("{}", watched.round() as u64)),
            ("position", number(playback.map(|playback| playback.position))),
            ("duration", number(playback.and_then(|playback| playback.duration))),
            ("speed", number(playback.and_then(|playback| playback.speed))),
            ("width", shown.as_ref().map(|item| item.width.to_string()).unwrap_or_default()),
            ("height", shown.as_ref().map(|item| item.height.to_string()).unwrap_or_default()),
        ]
    }

    /// Starts `script`, called `name`, on the file at `target`, and follows it if it is one that waits.
    fn start_script(&self, name: &str, script: crate::services::scripts::Script, target: Option<&std::path::Path>, values: &[(&str, String)]) {
        let mut child = match script.spawn(target, values) {
            Ok(child) => child,
            Err(err) => {
                self.report_script_problem(&format!("Could not run {name}: {err}"));
                return;
            }
        };
        let weak = self.downgrade();
        let wait = script.wait;
        glib::spawn_future_local(async move {
            // Waiting reaps the script either way, so a script that is not followed leaves no process behind.
            let status = gio::spawn_blocking(move || child.wait()).await;
            let problem = match status {
                Ok(Ok(status)) if !status.success() => Some(format!("{} ended with {status}", script.name)),
                Ok(Err(err)) => Some(format!("Could not wait for {}: {err}", script.name)),
                Err(_) => Some(format!("Waiting for {} panicked", script.name)),
                Ok(Ok(_)) => None,
            };
            let Some(window) = weak.upgrade() else { return };
            if let Some(problem) = problem {
                window.report_script_problem(&problem);
            }
            if wait {
                window.reload_folder();
            }
        });
    }

    /// Tells the user, and the terminal, what went wrong with a script.
    fn report_script_problem(&self, problem: &str) {
        eprintln!("rsimgv: {problem}");
        self.notify_error(problem);
    }

    /// Lists the folder shown again, keeping the item selected.
    fn reload_folder(&self) {
        let (Some(browse), Some(path)) = (self.active_browse(), self.current_path()) else { return };
        if let Some(name) = browse.selected_name() {
            browse.set_pending(&path, move |view| {
                view.select_named(&name);
            });
        }
        browse.set_path(&path);
    }

    pub fn viewer_is_open(&self) -> bool {
        self.imp().viewer_open.get()
    }

    /// Whether the viewer is showing a video with its manual crop editor open.
    pub(super) fn viewer_is_crop_editing(&self) -> bool {
        self.imp().viewer.is_crop_editing()
    }

    /// Moves to the next or previous folder that holds a picture or video, in depth-first order of the folder tree.
    /// Browsing, the folder's first picture or video is selected going forward, and its last going back. In the
    /// viewer, the first picture or video is shown either way. Returns the folder moved to, or `None` when there is no
    /// such folder, in which case the window stays where it is.
    pub fn step_media_folder(&self, forward: bool) -> Option<Location> {
        let current = self.current_path()?;
        let target = walk_folder(&current, self.media_filter(), forward, true)?;
        self.show_media_folder(target, forward, false)
    }

    /// Shows the next folder, or the previous one, in depth-first order of the folder tree. Returns the folder shown,
    /// or `None` when there is no such folder, in which case the window stays where it is.
    pub fn step_folder(&self, forward: bool) -> Option<Location> {
        let current = self.current_path()?;
        let target = walk_folder(&current, self.media_filter(), forward, false)?;
        self.navigate(&target).then_some(target)
    }

    /// Steps to the next or previous folder with media, as `step_media_folder` does, for the keys. The tree is walked
    /// on a worker thread, so a large or slow tree does not freeze the window while it is searched.
    pub fn step_media_folder_later(&self, forward: bool) {
        self.walk_media_folder_later(forward, false);
    }

    /// Finds the next or previous folder with media on a worker thread and shows it, as `show_media_folder` does.
    fn walk_media_folder_later(&self, forward: bool, viewer_last: bool) {
        let Some(current) = self.current_path() else { return };
        let generation = self.imp().navigation_generation.get();
        let filter = self.media_filter();
        let weak = self.downgrade();
        glib::spawn_future_local(async move {
            let walked_from = current.clone();
            let walked = gio::spawn_blocking(move || walk_folder(&walked_from, filter, forward, true)).await;
            if let (Some(window), Some(target)) = (weak.upgrade(), walked.ok().flatten()) {
                // A navigation since the walk started wins: its folder is no longer the walk's start.
                if window.imp().navigation_generation.get() == generation && window.current_path().as_ref() == Some(&current) {
                    window.show_media_folder(target, forward, viewer_last);
                }
            }
        });
    }

    /// Shows the next or previous folder, as `step_folder` does, for the keys. The tree is walked on a worker thread.
    pub fn step_folder_later(&self, forward: bool) {
        let Some(current) = self.current_path() else { return };
        let generation = self.imp().navigation_generation.get();
        let filter = self.media_filter();
        let weak = self.downgrade();
        glib::spawn_future_local(async move {
            let walked_from = current.clone();
            let walked = gio::spawn_blocking(move || walk_folder(&walked_from, filter, forward, false)).await;
            if let (Some(window), Some(target)) = (weak.upgrade(), walked.ok().flatten()) {
                if window.imp().navigation_generation.get() == generation && window.current_path().as_ref() == Some(&current) {
                    window.navigate(&target);
                }
            }
        });
    }

    /// Which files count as media when stepping from folder to folder: the pictures and videos the settings show, and
    /// hidden ones only if hidden files are.
    fn media_filter(&self) -> crate::fs::walk::MediaFilter {
        let settings = self.imp().settings.get();
        let flag = |key: &str| settings.is_some_and(|settings| settings.boolean(key));
        crate::fs::walk::MediaFilter { show_hidden: flag("browse.show-hidden"), images: flag("browse.show-images"), videos: flag("browse.show-videos") }
    }

    /// Whether hidden folders are listed, from the settings.
    fn show_hidden(&self) -> bool {
        self.imp().settings.get().is_some_and(|settings| settings.boolean("browse.show-hidden"))
    }

    /// Opens the folder `target` that a media-folder step found: in the viewer its first picture or video is shown, or
    /// its last with `viewer_last`, and while browsing its first or last is selected, once the folder has listed.
    /// Returns the folder moved to, or `None` when the window could not move there.
    fn show_media_folder(&self, target: Location, forward: bool, viewer_last: bool) -> Option<Location> {
        // The arrangement waits for the folder to list, so it is set before the folder is shown.
        let viewer = self.viewer_is_open();
        let last = !forward && !viewer;
        let weak = self.downgrade();
        let view = self.active_browse();
        if let Some(view) = &view {
            view.set_pending(&target, move |view: &BrowseView| {
                if viewer {
                    let mut paths = view.media_paths();
                    let item = if viewer_last { paths.pop() } else { paths.into_iter().next() };
                    if let (Some(window), Some(path)) = (weak.upgrade(), item) {
                        window.open_viewer(view, &path);
                    }
                } else {
                    view.select_media(last);
                }
            });
        }
        if self.navigate(&target) {
            Some(target)
        } else {
            if let Some(view) = &view {
                view.clear_pending();
            }
            None
        }
    }

    /// Moves to the folder above the one shown.
    fn go_up(&self) {
        if let Some(parent) = self.current_path().and_then(|path| path.parent()) {
            self.navigate(&parent);
        }
    }

    /// Every open tab, in tab order.
    pub fn tabs(&self) -> Vec<TabInfo> {
        let imp = self.imp();
        let selected = imp.tab_view.selected_page().and_then(|page| tab_id(&page));
        (0..imp.tab_view.n_pages())
            .filter_map(|index| {
                let id = tab_id(&imp.tab_view.nth_page(index))?;
                Some(TabInfo { id, index: index as usize, path: self.tab_path(id), active: Some(id) == selected })
            })
            .collect()
    }

    /// The position of the selected tab.
    pub fn current_index(&self) -> Option<usize> {
        let page = self.imp().tab_view.selected_page()?;
        (0..self.imp().tab_view.n_pages()).position(|index| self.imp().tab_view.nth_page(index) == page)
    }

    /// The id of the tab at `index`, if there is one.
    pub fn tab_id_at(&self, index: usize) -> Option<u64> {
        let imp = self.imp();
        if index >= imp.tab_view.n_pages() as usize {
            return None;
        }
        tab_id(&imp.tab_view.nth_page(index as i32))
    }

    /// Closes the tab with `id`. The last tab stays open, as it does when closed by hand.
    pub fn close_tab(&self, id: u64) -> bool {
        match self.page_for_tab(id) {
            Some(page) => {
                self.imp().tab_view.close_page(&page);
                true
            }
            None => false,
        }
    }

    /// The name of the item selected in the selected tab, if one is.
    pub fn selected_file(&self) -> Option<String> {
        let imp = self.imp();
        let page = imp.tab_view.selected_page()?;
        let browse = page.child().downcast::<BrowseView>().ok()?;
        browse.selected_name()
    }

    /// The items marked in the selected tab's browse view.
    pub fn marked_paths(&self) -> Vec<Location> {
        self.active_browse().map(|browse| browse.marked_paths()).unwrap_or_default()
    }

    /// Marks exactly the listed items among `paths` in the selected tab's browse view, and unmarks the rest.
    /// Returns the marked items afterwards, in listed order.
    pub fn set_marked_paths(&self, paths: &[Location]) -> Vec<Location> {
        let Some(browse) = self.active_browse() else { return Vec::new() };
        browse.set_marked_paths(paths);
        browse.marked_paths()
    }

    /// Whether the playlist panel is shown beside the page or in its own window.
    pub fn playlist_shown(&self) -> bool {
        self.imp().playlist_shown.get() || self.imp().playlist_window.borrow().is_some()
    }

    /// Shows or hides the playlist panel beside the page. While the playlist is in its own window it is
    /// already shown there, so asking to show it does nothing; asking to hide it puts it back beside the
    /// page, hidden.
    pub fn set_playlist_shown(&self, shown: bool) {
        if self.imp().playlist_window.borrow().is_some() {
            if !shown {
                let settings = crate::settings::app_settings();
                self.attach_playlist(&settings);
                self.active_playlist_split().set_show_sidebar(false);
            }
            return;
        }
        self.active_playlist_split().set_show_sidebar(shown);
    }

    /// Adds the pictures and videos among `targets`, and those in and under the ones that are folders, to
    /// the playlist's end, skipping ones already there. Returns how many were added.
    pub fn playlist_add(&self, targets: Vec<Location>) -> usize {
        let files = media_among(&targets, self.show_hidden());
        if files.is_empty() {
            return 0;
        }
        let added = playlist::with(|list| list.add(files.iter().cloned()));
        if added > 0 {
            self.playlist_changed();
        }
        added
    }

    /// Removes `paths` from the playlist, and whatever is under those that are folders. Returns how many went.
    pub fn playlist_remove(&self, paths: &[Location]) -> usize {
        let removed = playlist::with(|list| list.remove_under(paths));
        if removed > 0 {
            self.playlist_changed();
        }
        removed
    }

    /// Removes the item at `index` in the order the playlist shows, if there is one, and gives its path back.
    pub fn playlist_remove_at(&self, index: usize) -> Option<Location> {
        let path = playlist::with(|list| list.order().get(index).cloned())?;
        playlist::with(|list| list.remove_at(index)).then(|| {
            self.playlist_changed();
            path
        })
    }

    /// Takes every item off the playlist. Returns how many there were.
    pub fn playlist_clear(&self) -> usize {
        let removed = playlist::with(|list| list.len());
        if removed > 0 {
            playlist::with(|list| list.clear());
            self.playlist_changed();
        }
        removed
    }

    /// Makes the playlist `targets` (the pictures and videos among them, each once, in order), in one
    /// change, with the item at `current` in `targets` as the item to start from. Where the playlist
    /// already is what `targets` gives, its items are left alone -- titles, lengths and played marks
    /// kept, and the viewer undisturbed -- and only its current item is aligned. Returns the total, the
    /// item it is on afterwards, and whether the items changed.
    pub fn playlist_replace(&self, targets: Vec<Location>, current: Option<usize>) -> (usize, Option<usize>, bool) {
        let wanted = current.and_then(|index| targets.get(index).cloned());
        let mut files: Vec<Location> = Vec::new();
        for file in media_among(&targets, self.show_hidden()) {
            if !files.contains(&file) {
                files.push(file);
            }
        }
        let changed = playlist::with(|list| {
            if list.order() == files.as_slice() {
                if let Some(wanted) = &wanted {
                    list.set_current_path(wanted);
                }
                return false;
            }
            // What an item that survives the replacement already knows follows it to its new place.
            let kept: Vec<(Location, Option<String>, Option<f64>, bool)> = files
                .iter()
                .filter(|path| list.contains(path))
                .map(|path| (path.clone(), list.custom_title(path), list.duration(path), list.is_played(path)))
                .collect();
            list.clear();
            list.add(files.iter().cloned());
            for (path, title, duration, played) in kept {
                if let Some(title) = title {
                    list.set_title(&path, &title);
                }
                if let Some(duration) = duration {
                    list.set_duration(&path, duration);
                }
                if played {
                    list.mark_played(&path);
                }
            }
            if let Some(wanted) = &wanted {
                list.set_current_path(wanted);
            }
            true
        });
        if changed {
            self.playlist_changed();
        } else {
            self.playlist_position_changed();
        }
        let (total, current) = playlist::with(|list| (list.len(), list.current()));
        (total, current, changed)
    }

    /// Reads the playlist file `path` and makes the playlist what it holds (`replace`), or adds it to the
    /// end. Reading waits on the file, which is small. Gives how many items it held and how many entries
    /// were left out for not being a picture or video on this computer.
    pub fn playlist_load_file(&self, path: Location, replace: bool) -> Result<(usize, usize), String> {
        let name = path.name();
        let loaded = read_playlist_file(&path).map_err(|err| format!("could not read {name}: {err}"))?;
        if loaded.paths.is_empty() {
            return Err(format!("{name} has no pictures or videos on this computer"));
        }
        let (count, skipped) = self.apply_loaded_playlist(loaded, replace, replace.then_some(path));
        self.playlist_changed();
        Ok((count, skipped))
    }

    /// Writes the playlist to `path`, in the format its extension names (a name without one becomes an
    /// XSPF file), and remembers it as the playlist's file. Gives the file written. Unlike
    /// `write_playlist_file`, which answers the dialog's choice later, this writes here and reports back.
    pub fn save_playlist_to(&self, path: Location) -> Result<Location, String> {
        if !path.is_local() {
            return Err("a playlist can only be saved to a file on this computer".to_owned());
        }
        let (path, file_format) = match Format::from_path(&path) {
            Some(file_format) => (path, file_format),
            None => {
                let mut name = path.file_name().unwrap_or_default();
                name.push(".xspf");
                let folder = path.parent().unwrap_or_else(|| path.clone());
                (folder.join(name), Format::Xspf)
            }
        };
        self.cache_playlist_durations();
        let (entries, state) = playlist::with(|list| {
            let order = if file_format == Format::Xspf { list.items() } else { list.order() };
            let entries: Vec<format::Item> = order.iter().map(|path| (path.clone(), list.title(path), list.duration(path))).collect();
            let state = if file_format == Format::Xspf { list.state() } else { list.export_state() };
            (entries, state)
        });
        let text = format::write(file_format, &entries, &state);
        let file = path.as_local_path().ok_or_else(|| "a playlist can only be saved to a file on this computer".to_owned())?;
        crate::storage::atomic_file::write(file, text.as_bytes()).map_err(|err| format!("could not save {}: {err}", path.name()))?;
        playlist::with(|list| list.set_source(Some(path.clone())));
        Ok(path)
    }

    pub fn show_sidebar(&self) -> bool {
        self.imp().split.show_sidebar()
    }

    pub fn set_show_sidebar(&self, shown: bool) {
        self.imp().split.set_show_sidebar(shown);
        self.update_context_highlights();
    }

    /// Goes one step back, or forward, in the folders shown. Returns whether there was a step to take.
    pub fn step_history(&self, forward: bool) -> bool {
        let navigation = &self.imp().navigation;
        let (history, _, index) = navigation.history_state();
        let possible = if forward { index + 1 < history.len() } else { index > 0 };
        if !possible {
            return false;
        }
        if forward {
            navigation.forward();
        } else {
            navigation.back();
        }
        true
    }

    /// Goes up `levels` folders, stopping at the root. Returns how many levels were climbed.
    pub fn go_up_levels(&self, levels: u32) -> usize {
        let mut climbed = 0;
        for _ in 0..levels {
            let Some(parent) = self.current_path().and_then(|path| path.parent()) else {
                break;
            };
            if !self.navigate(&parent) {
                break;
            }
            climbed += 1;
        }
        climbed
    }

    /// The position of the item selected in the selected tab, if one is selected.
    pub fn selected_position(&self) -> Option<usize> {
        let page = self.imp().tab_view.selected_page()?;
        let browse = page.child().downcast::<BrowseView>().ok()?;
        browse.selected_position().map(|position| position as usize)
    }

    /// Selects the item at `index` in the selected tab, counting from the end for a negative index. Returns the
    /// name of the item selected.
    pub fn select_at_index(&self, index: i64) -> Option<String> {
        let page = self.imp().tab_view.selected_page()?;
        let browse = page.child().downcast::<BrowseView>().ok()?;
        browse.select_at(index)
    }

    /// Bookmarks `path`, under `name` or its own name, and saves the bookmarks.
    pub fn add_bookmark(&self, path: &Location, name: Option<String>) {
        let name = name.unwrap_or_else(|| bookmarks::default_name(path));
        bookmarks::with(|list| bookmarks::add(list, path.clone(), name));
        self.bookmarks_changed();
    }

    /// Removes the bookmark for `path`, if there is one, and saves the bookmarks.
    pub fn remove_bookmark(&self, path: &Location) {
        bookmarks::with(|list| list.retain(|bookmark| bookmark.path != *path));
        self.bookmarks_changed();
    }

    /// The id of the selected tab, if one is open.
    pub fn current_tab_id(&self) -> Option<u64> {
        self.imp().tab_view.selected_page().and_then(|page| tab_id(&page))
    }

    pub fn has_tab(&self, id: u64) -> bool {
        self.page_for_tab(id).is_some()
    }

    /// Opens `path` in a new tab, switching to it if `activate` is set, and returns the new tab's id.
    pub fn open_tab_at(&self, path: &Location, activate: bool) -> u64 {
        self.add_tab(path, activate)
    }

    /// Selects the tab with `id`. Returns whether there is such a tab.
    pub fn activate_tab(&self, id: u64) -> bool {
        match self.page_for_tab(id) {
            Some(page) => {
                self.imp().tab_view.set_selected_page(&page);
                true
            }
            None => false,
        }
    }

    /// The items in the tab with `id`, or `None` if there is no such tab.
    pub fn tab_files(&self, id: u64) -> Option<Vec<ListedFile>> {
        let page = self.page_for_tab(id)?;
        let browse = page.child().downcast::<BrowseView>().ok()?;
        Some(browse.entries())
    }

    /// Selects the item named or pathed `file` in the tab with `id`. Returns the name selected, or `None` if
    /// the tab or the item does not exist. Where the tab's folder is still listing -- no model to select in
    /// yet -- the selection is arranged for when it lists, and its name is returned: a caller that has just
    /// navigated there (Stash asking rsimgv to open a file, say) need not fail on the listing still being
    /// out, and can confirm with `selected_file` once it lands.
    pub fn select_in_tab(&self, id: u64, file: &str) -> Option<String> {
        let page = self.page_for_tab(id)?;
        let browse = page.child().downcast::<BrowseView>().ok()?;
        browse.select_named(file).or_else(|| browse.defer_select(file))
    }

    /// Opens a new tab at `path` and switches to it.
    pub fn open_tab(&self, path: &Location) {
        self.add_tab(path, true);
    }

    /// Opens a new tab at `path` behind the current one, leaving the current tab selected.
    pub fn open_background_tab(&self, path: &Location) {
        self.add_tab(path, false);
    }

    fn add_tab(&self, path: &Location, select: bool) -> u64 {
        let imp = self.imp();
        let id = imp.next_tab.get();
        imp.next_tab.set(id + 1);
        imp.tabs.borrow_mut().insert(
            id,
            TabState {
                path: Some(path.clone()),
                history: vec![path.clone()],
                selections: vec![None],
                index: 0,
                tree: TreeSnapshot::revealing(path),
            },
        );
        let browse = BrowseView::new();
        browse.set_widget_name(&id.to_string());
        self.attach_browse(&browse);
        let page = imp.tab_view.append(&browse);
        label_page(&page, path);
        // A tab opened in the background loads its folder now; its history and tree wait in its state.
        if !select && imp.tab_view.n_pages() > 1 {
            browse.set_path(path);
            self.apply_folder_sort(&browse);
            return id;
        }
        imp.tab_view.set_selected_page(&page);
        self.sync_active_browse();
        if imp.active_tab.get() != Some(id) {
            self.switch_to_tab(id);
        }
        id
    }

    /// Records what the active tab shows, so switching away from it keeps it.
    fn save_active_tab(&self) {
        let imp = self.imp();
        let Some(id) = imp.active_tab.get() else { return };
        let (history, selections, index) = imp.navigation.history_state();
        let state = TabState {
            path: self.current_path(),
            history,
            selections,
            index,
            tree: imp.tree.snapshot(),
        };
        imp.tabs.borrow_mut().insert(id, state);
    }

    /// Shows tab `id`: its history, its folder, and its tree.
    fn switch_to_tab(&self, id: u64) {
        let imp = self.imp();
        let Some(state) = imp.tabs.borrow().get(&id).cloned() else { return };
        imp.active_tab.set(Some(id));
        imp.navigation.set_history_state(state.history, state.selections, state.index);
        if let Some(path) = &state.path {
            self.show_path(path);
        }
        imp.tree.restore(state.tree);
    }

    /// Routes every widget's request to navigate into the window's signal handling.
    fn connect_sources(&self) {
        let imp = self.imp();
        let weak = self.downgrade();

        // A folder picked in the tree is highlighted but not opened.
        imp.tree.connect_open_in_new_tab_requested({
            let weak = weak.clone();
            move |_, path| {
                if let Some(window) = weak.upgrade() {
                    window.open_background_tab(path);
                }
            }
        });
        imp.tree.connect_location_selected({
            let weak = weak.clone();
            move |_, path| {
                if let Some(window) = weak.upgrade() {
                    window.navigate_with(path, Reveal::SelectOnly);
                }
            }
        });
        imp.bookmarks_list.connect_row_activated({
            let weak = weak.clone();
            move |_, row| {
                let Some(window) = weak.upgrade() else { return };
                let path = bookmarks::with(|list| list.get(row.index() as usize).map(|bookmark| bookmark.path.clone()));
                if let Some(path) = path {
                    window.go_to(&path);
                }
                // A folder that could not be opened, or the one already shown, leaves the highlight as it was.
                window.sync_bookmark_selection();
            }
        });
        // The header's buttons pick the tree's root, and show which one it has.
        for (button, root) in [
            (&*imp.filesystem_root_button, Location::local("/")),
            (&*imp.filesystem_home_button, Location::local(glib::home_dir())),
        ] {
            let weak = weak.clone();
            button.connect_toggled(move |button| {
                if let (true, Some(window)) = (button.is_active(), weak.upgrade()) {
                    window.set_tree_root(&root);
                }
            });
        }
        imp.tree.connect_root_changed({
            let weak = weak.clone();
            move |_| {
                if let Some(window) = weak.upgrade() {
                    window.sync_tree_root_buttons();
                }
            }
        });
        self.sync_tree_root_buttons();
        imp.viewer.connect_item_changed({
            let weak = weak.clone();
            move |_, path| {
                let Some(window) = weak.upgrade() else { return };
                // The playlist's items are nothing to do with the folder shown, which keeps its selection.
                if window.imp().playlist_playing.get() {
                    window.playlist_item_shown(path);
                } else if let Some(view) = window.active_browse() {
                    window.remember_file(path);
                    view.select_named(&path.to_stored());
                }
            }
        });
        imp.viewer.connect_file_dropped({
            let weak = weak.clone();
            move |_, path| {
                if let Some(window) = weak.upgrade() {
                    window.open_dropped_file(path);
                }
            }
        });
        imp.viewer.connect_back_requested({
            let weak = weak.clone();
            move |_| {
                if let Some(window) = weak.upgrade() {
                    window.close_viewer();
                }
            }
        });
        imp.viewer.connect_folder_end_reached({
            let weak = weak.clone();
            move |_, forward| {
                if let Some(window) = weak.upgrade() {
                    // Stepping back past the first item goes on from the last item of the folder before.
                    window.walk_media_folder_later(forward, !forward);
                }
            }
        });
        imp.navigation.connect_open_location({
            let weak = weak.clone();
            move |_, path| {
                if let Some(window) = weak.upgrade() {
                    window.navigate(path);
                }
            }
        });
        imp.path_bar.connect_open_location({
            let weak = weak.clone();
            move |_, path, target| {
                let Some(window) = weak.upgrade() else { return };
                match target {
                    OpenTarget::Here => {
                        window.navigate(path);
                    }
                    OpenTarget::NewTab => window.open_background_tab(path),
                    OpenTarget::NewWindow => window.open_in_new_window(path),
                }
            }
        });
        imp.path_bar.connect_properties_requested({
            let weak = weak.clone();
            move |_, path| {
                if let Some(window) = weak.upgrade() {
                    window.show_properties(vec![path.clone()]);
                }
            }
        });
        imp.path_bar.connect_edit_location({
            let weak = weak.clone();
            move |_| {
                if let Some(window) = weak.upgrade() {
                    window.edit_location();
                }
            }
        });

        imp.location_entry.connect_activate({
            let weak = weak.clone();
            move |entry| {
                if let Some(window) = weak.upgrade() {
                    window.commit_entry(&entry.text());
                }
            }
        });
        let focus = gtk::EventControllerFocus::new();
        let entry_weak = weak.clone();
        focus.connect_leave(move |_| {
            if let Some(window) = entry_weak.upgrade() {
                window.show_path_bar();
            }
        });
        imp.location_entry.add_controller(focus);
        let keys = gtk::EventControllerKey::new();
        let escape_weak = weak.clone();
        keys.connect_key_pressed(move |_, key, _, _| {
            if key != gdk::Key::Escape {
                return glib::Propagation::Proceed;
            }
            if let Some(window) = escape_weak.upgrade() {
                window.show_path_bar();
            }
            glib::Propagation::Stop
        });
        imp.location_entry.add_controller(keys);


        // Each tab keeps its own folder, history, and tree. Switching saves the one left and shows the one chosen.
        imp.tab_view.connect_selected_page_notify({
            let weak = weak.clone();
            move |view| {
                let Some(window) = weak.upgrade() else { return };
                window.save_active_tab();
                if let Some(id) = view.selected_page().and_then(|page| tab_id(&page)) {
                    window.switch_to_tab(id);
                }
                window.sync_active_browse();
            }
        });
        // The tab context menu is one menu object, set on the view up front so the bar always has it.
        // Each time it is about to show, its items are rebuilt for the tab that was right-clicked.
        let tab_menu = gio::Menu::new();
        imp.tab_view.set_menu_model(Some(&tab_menu));
        imp.tab_view.connect_setup_menu(move |_, page| {
            tab_menu.remove_all();
            let Some(id) = page.and_then(tab_id) else { return };
            let target = id.to_variant();
            let item = |label: &str, action: &str| menus::targeted(label, action, &target);
            tab_menu.append_item(&item("_Duplicate Tab", "win.tab-duplicate"));
            tab_menu.append_item(&item("Open in New _Window", "win.tab-new-window"));
            tab_menu.append_item(&item("Copy _Path", "win.tab-copy-path"));
            let close = gio::Menu::new();
            close.append_item(&item("Close _Other Tabs", "win.tab-close-others"));
            close.append_item(&item("_Close Tab", "win.tab-close"));
            tab_menu.append_section(None, &close);
        });
        imp.tab_view.connect_close_page({
            let weak = weak.clone();
            move |view, page| {
                let Some(window) = weak.upgrade() else { return glib::Propagation::Stop };
                // The last tab stays open.
                if view.n_pages() <= 1 {
                    view.close_page_finish(page, false);
                    return glib::Propagation::Stop;
                }
                if let Some(id) = tab_id(page) {
                    window.imp().tabs.borrow_mut().remove(&id);
                    if window.imp().active_tab.get() == Some(id) {
                        window.imp().active_tab.set(None);
                    }
                }
                view.close_page_finish(page, true);
                glib::Propagation::Stop
            }
        });
        imp.tree.connect_item_context_requested({
            let weak = weak.clone();
            move |tree, node, x, y| {
                if let Some(window) = weak.upgrade() {
                    window.show_context_menu(tree.upcast_ref(), node.location(), node.is_dir(), x, y);
                }
            }
        });
    }

    /// Makes the browse view of the selected tab the active one, which watches its folder, and the others
    /// inactive. The viewer does not change this: its folder stays active while it is open.
    fn sync_active_browse(&self) {
        let tabs = &self.imp().tab_view;
        let selected = tabs.selected_page();
        for index in 0..tabs.n_pages() {
            let page = tabs.nth_page(index);
            if let Ok(browse) = page.child().downcast::<BrowseView>() {
                browse.set_active(selected.as_ref() == Some(&page));
            }
        }
        // The search bar's search applies to the tab shown, so it is given to that tab's view.
        if let (Some(browse), Some(search)) = (self.active_browse(), self.imp().browse_search.get()) {
            browse.set_search(search.search());
        }
        self.sync_sort_actions();
    }

    /// Sorts `browse` as its folder is remembered, or else by the default. The folder is listed before this, while
    /// the view is not sorting, so a change of sort does not first sort the folder it is leaving.
    fn apply_folder_sort(&self, browse: &BrowseView) {
        let Some(settings) = self.imp().settings.get() else { return };
        let remembered = browse.path().filter(|_| settings.boolean("browse.sort.remember-per-folder")).and_then(|path| crate::fs::folder_sort::remembered(&path));
        let (by, order) = match remembered {
            Some(sort) => (sort.by, sort.order),
            None => (settings.string("browse.sort.by").to_string(), settings.string("browse.sort.order").to_string()),
        };
        if browse.sort_by() != by {
            browse.set_sort_by(by);
        }
        if browse.sort_order() != order {
            browse.set_sort_order(order);
        }
        if self.active_browse().as_ref() == Some(browse) {
            self.sync_sort_actions();
        }
    }

    /// Applies a change of the default sort, or of whether folders remember theirs, to every tab.
    fn apply_sort_settings(&self) {
        let tabs = &self.imp().tab_view;
        for index in 0..tabs.n_pages() {
            if let Ok(browse) = tabs.nth_page(index).child().downcast::<BrowseView>() {
                self.apply_folder_sort(&browse);
            }
        }
        self.sync_sort_actions();
    }

    /// Has the sort menu show how the active tab is sorted, or with no tab the default.
    fn sync_sort_actions(&self) {
        let Some(settings) = self.imp().settings.get() else { return };
        let (by, order) = match self.active_browse() {
            Some(browse) => (browse.sort_by(), browse.sort_order()),
            None => (settings.string("browse.sort.by").to_string(), settings.string("browse.sort.order").to_string()),
        };
        for (key, value) in [("sort-by", by.clone()), ("sort-order", order)] {
            if let Some(action) = self.lookup_action(key).and_downcast::<gio::SimpleAction>() {
                action.set_state(&value.to_variant());
            }
        }
        self.sync_sort_order_labels(&by);
    }

    /// Has the sort menu's two direction items say what they do under the sort chosen, such as
    /// "Oldest first" and "Newest first" under modification time, rather than "Ascending" and
    /// "Descending" for every sort. The items are replaced in place, as `menus::refresh` does.
    fn sync_sort_order_labels(&self, by: &str) {
        let Some(menu) = self.imp().sort_button.menu_model().and_then(|model| model.downcast::<gio::Menu>().ok()) else { return };
        let (ascending, descending) = sort_direction_labels(by);
        for section_index in 0..menu.n_items() {
            let Some(section) = menu.item_link(section_index, "section").and_then(|model| model.downcast::<gio::Menu>().ok()) else { continue };
            for position in 0..section.n_items() {
                let action = section.item_attribute_value(position, "action", None).and_then(|value| value.get::<String>());
                if action.as_deref() != Some("win.sort-order") {
                    continue;
                }
                let Some(target) = section.item_attribute_value(position, "target", None) else { continue };
                let label = if target.get::<String>().as_deref() == Some("descending") { descending } else { ascending };
                let item = menus::targeted(label, "win.sort-order", &target);
                section.remove(position);
                section.insert_item(position, &item);
            }
        }
    }

    /// Applies a choice in the sort menu: to the folder shown alone while folders remember their sorts, otherwise to
    /// the default, which every tab follows.
    fn choose_sort(&self, key: &str, value: &str) {
        let Some(settings) = self.imp().settings.get() else { return };
        let remembering = self.active_browse().filter(|_| settings.boolean("browse.sort.remember-per-folder"));
        let Some((browse, path)) = remembering.and_then(|browse| browse.path().map(|path| (browse, path))) else {
            let _ = settings.set_string(key, value);
            return;
        };
        match key {
            "browse.sort.by" => browse.set_sort_by(value),
            _ => browse.set_sort_order(value),
        }
        let sort = crate::fs::folder_sort::FolderSort { by: browse.sort_by(), order: browse.sort_order() };
        if let Err(err) = crate::fs::folder_sort::remember(&path, &sort) {
            eprintln!("rsimgv: could not remember the sort of {}: {err}", path.display());
        }
        self.sync_sort_actions();
    }

    /// Shows the search bar over the browse view, or hides it and shows every item again.
    fn toggle_browse_search(&self) {
        if let Some(search) = self.imp().browse_search.get() {
            search.toggle();
        }
    }

    /// Shows the browse view's search bar if it is hidden, and moves the focus to its field.
    fn focus_browse_search(&self) {
        if let Some(search) = self.imp().browse_search.get() {
            search.focus();
        }
    }

    /// The browse view of the selected tab.
    fn active_browse(&self) -> Option<BrowseView> {
        self.imp()
            .tab_view
            .selected_page()
            .and_then(|page| page.child().downcast::<BrowseView>().ok())
    }

    /// Connects a tab's browse view to the settings, its context menu, and opening folders.
    fn attach_browse(&self, browse: &BrowseView) {
        let imp = self.imp();
        // A folder that changes while the viewer shows it keeps the viewer's items in step with it.
        let weak_window = self.downgrade();
        browse.connect_listing_changed(move |view| {
            let Some(window) = weak_window.upgrade() else { return };
            let shows_folder = window.imp().viewer_open.get() && !window.imp().playlist_playing.get();
            if shows_folder && window.active_browse().as_ref() == Some(view) {
                window.imp().viewer.update_paths(view.media_paths());
            }
        });
        if let Some(settings) = imp.settings.get() {
            settings.bind("browse.item-size", browse, "item-size").build();
            settings.bind("browse.filename-display", browse, "filename-display").build();
            settings.bind("browse.show-directories", browse, "show-directories").build();
            settings.bind("browse.info.layout", browse, "info-layout").build();
            set_info_fields_from(settings, browse);
            // Guarded by the browse view itself: a closed tab's handler disconnects itself instead of
            // accumulating on the shared Settings for every tab ever opened.
            let weak = browse.downgrade();
            let guard = browse.downgrade();
            imp.action_guards.borrow_mut().push(settings.connect_guarded("browse.info.fields", guard, move |settings| {
                if let Some(browse) = weak.upgrade() {
                    set_info_fields_from(settings, &browse);
                }
            }));
            settings.bind("browse.media-only", browse, "media-only").build();
            settings.bind("browse.show-images", browse, "show-images").build();
            settings.bind("browse.show-videos", browse, "show-videos").build();
            settings.bind("browse.favourites-only", browse, "favourites-only").build();
            settings.bind("thumbnails.crop", browse, "thumbnail-crop").build();
            settings.bind("browse.favourite-badge", browse, "favourite-badge").build();
            settings.bind("browse.rating-badge", browse, "rating-badge").build();
            settings.bind("browse.playlist-badge", browse, "playlist-badge").build();
            settings.bind("browse.watched-badge", browse, "watched-badge").build();
            settings.bind("browse.badge-background", browse, "badge-background").build();
            settings.bind("browse.badge-layout", browse, "badge-layout").build();
            settings.bind("browse.badge-size", browse, "badge-size").build();
            settings.bind("browse.badge-margin", browse, "badge-margin").build();
            settings.bind("browse.remote-titles", browse, "remote-titles").build();
            settings.bind("browse.video-frame-previews", browse, "video-frame-previews").build();
            settings.bind("video.mpv.args", browse, "mpv-options").build();
            settings.bind("browse.folder-previews.enabled", browse, "directory-previews").build();
            settings.bind("browse.folder-previews.cycle", browse, "folder-preview-cycle").build();
            settings.bind("browse.folder-previews.count", browse, "folder-preview-count").build();
            settings.bind("browse.folder-previews.fit", browse, "folder-preview-fit").build();
            settings.bind("browse.show-hidden", browse, "show-hidden").build();
        }
        self.apply_folder_sort(browse);
        // The active tab's selection is what the history remembers for its current location.
        browse.connect_selection_changed({
            let weak = self.downgrade();
            move |view, name| {
                if let Some(window) = weak.upgrade() {
                    if window.active_browse().as_ref() == Some(view) {
                        window.imp().navigation.set_selected((!name.is_empty()).then(|| name.to_owned()));
                    }
                    crate::plugins::queue_event(
                        "selection.changed",
                        serde_json::json!({"path": view.path().map(|path| path.to_stored()), "selected": name}),
                    );
                }
            }
        });
        let weak = self.downgrade();
        browse.connect_file_activated({
            let weak = weak.clone();
            move |view, path| {
                if let Some(window) = weak.upgrade() {
                    window.open_viewer(view, path);
                }
            }
        });
        browse.connect_open_in_new_tab_requested({
            let weak = weak.clone();
            move |_, path| {
                if let Some(window) = weak.upgrade() {
                    window.open_background_tab(path);
                }
            }
        });
        browse.connect_item_context_requested({
            let weak = weak.clone();
            move |browse, path, is_dir, x, y| {
                if let Some(window) = weak.upgrade() {
                    window.show_context_menu(browse.upcast_ref(), path, is_dir, x, y);
                }
            }
        });
        browse.connect_directory_activated(move |_, path| {
            if let Some(window) = weak.upgrade() {
                window.navigate(path);
            }
        });
    }

    fn edit_location(&self) {
        let imp = self.imp();
        let entry = &*imp.location_entry;
        let text = self.current_path().map(|path| path.to_stored()).unwrap_or_default();
        entry.set_text(&text);
        entry.remove_css_class("error");
        imp.title_stack.set_visible_child(entry);
        entry.grab_focus();
        entry.select_region(0, -1);
    }

    /// Navigates to what was typed. The entry stays open, marked as an error, if it is not a folder.
    fn commit_entry(&self, text: &str) {
        let location = Location::from_stored(&expand_home(text.trim()));
        if location.is_local() {
            let folder = crate::fs::container_of(&location).unwrap_or(location);
            self.finish_entry(self.navigate(&folder));
            return;
        }
        let (weak, typed) = (self.downgrade(), text.to_owned());
        glib::spawn_future_local(async move {
            let Some(window) = weak.upgrade() else { return };
            let found = window.stat_mounting(&location).await;
            // The answer is only wanted while what was typed is still there to be answered.
            if window.imp().location_entry.text() != typed {
                return;
            }
            let opened = match found {
                Ok(file) if file.is_dir() => window.navigate(&location),
                Ok(_) => window.open_known(&location, false, Destination::CurrentTab, false),
                Err(err) => {
                    window.report_unopened(&location, &err);
                    false
                }
            };
            window.finish_entry(opened);
        });
    }

    /// Closes the location entry if what was typed was opened, and marks it as an error otherwise.
    fn finish_entry(&self, opened: bool) {
        if opened {
            self.show_path_bar();
        } else {
            self.imp().location_entry.add_css_class("error");
        }
    }

    fn show_path_bar(&self) {
        let imp = self.imp();
        imp.title_stack.set_visible_child(&*imp.path_bar);
    }

    /// Opens the preferences dialog, whose rows are bound to the settings.
    pub fn show_preferences(&self) {
        self.present_preferences(None);
    }

    /// Tells the viewer that the history of the files with content hashes `hashes` was removed.
    pub fn forget_watch(&self, hashes: &[String]) {
        self.imp().viewer.forget_watch(hashes);
    }

    /// Shows the pictures and videos that have been viewed, and how long each has been watched.
    fn show_viewing_history(&self) {
        match crate::storage::watch_history::WatchHistory::shared() {
            Some(history) => super::history_dialog::present(self, history, self.imp().settings.get()),
            None => self.notify("The viewing history is not available"),
        }
    }

    /// Opens the preferences dialog where `target` names -- a page, a tab in it, or a preference row in a tab
    /// to highlight -- where it last stood where it names none, or on the first page where it never stood.
    /// While one is already
    /// open it is raised instead of building another: each dialog wires its own settings handlers, so a
    /// second one would stack a duplicate set on the shared `Settings`.
    fn present_preferences(&self, target: Option<&str>) {
        if let Some(settings) = self.imp().settings.get() {
            // Bound first: a `borrow()` temporary in the match scrutinee would live across the arms and
            // panic on the `borrow_mut()` that records a newly built dialog.
            let existing = self.imp().preferences_dialog.borrow().as_ref().and_then(glib::WeakRef::upgrade);
            let dialog = match existing {
                Some(dialog) => dialog,
                None => {
                    let dialog = PreferencesDialog::new(settings);
                    *self.imp().preferences_dialog.borrow_mut() = Some(dialog.downgrade());
                    dialog.close_on_outside_click(self.upcast_ref());
                    let window = self.downgrade();
                    adw::prelude::AdwDialogExt::connect_closed(&dialog, move |dialog| {
                        if let Some(window) = window.upgrade() {
                            *window.imp().preferences_target.borrow_mut() = Some(dialog.current_target());
                        }
                    });
                    dialog
                }
            };
            let target = target.filter(|target| *target != "default");
            let last = self.imp().preferences_target.borrow().clone();
            if let Some(target) = target.or(last.as_deref()) {
                dialog.show_target(target);
            }
            adw::prelude::AdwDialogExt::present(&dialog, Some(self));
        }
    }
}

/// How far one notch of the scroll wheel moves a video's volume, in percent, and its position, in seconds.
const WHEEL_VOLUME_STEP: f64 = 5.0;
const WHEEL_SEEK_STEP: f64 = 5.0;
/// How far the mouse buttons' seek actions go, in seconds.
const MOUSE_SEEK_SECONDS: f64 = 5.0;

/// The key a Mouse setting names, `ctrl`, `shift`, `alt` or `super`, as a modifier mask; empty for `none`, which any
/// held keys satisfy.
fn modifier_mask(name: &str) -> gtk::gdk::ModifierType {
    match name {
        "ctrl" => gtk::gdk::ModifierType::CONTROL_MASK,
        "shift" => gtk::gdk::ModifierType::SHIFT_MASK,
        "alt" => gtk::gdk::ModifierType::ALT_MASK,
        "super" => gtk::gdk::ModifierType::SUPER_MASK,
        _ => gtk::gdk::ModifierType::empty(),
    }
}

/// A mouse click waiting out the time for a double-click: the window it was pressed in, the button, what it does,
/// where it landed, and the timer that runs it. The window is held weakly, and a held click is only ever flushed by
/// its own window (by a later press there, or by its timer), so a press in one window can never execute another's
/// held action with this window's coordinates.
struct HeldClick {
    window: glib::WeakRef<Window>,
    button: u32,
    action: String,
    x: f64,
    y: f64,
    source: glib::SourceId,
}

thread_local! {
    /// The click being held back, if any. There is one, as a press of another button runs it at once.
    static PENDING_CLICK: std::cell::RefCell<Option<HeldClick>> = const { std::cell::RefCell::new(None) };
}

/// How far the pointer must go, in pixels, with the primary button held over the media frame before the window moves.
const WINDOW_DRAG_DISTANCE: f64 = 4.0;

/// The settings the viewer and the window title are set from, applied again whenever one changes.
const VIEWER_SETTINGS: [&str; 64] = [
    "video.crop.enabled",
    "video.crop.method",
    "video.crop.trim",
    "video.crop.ratio",
    "video.backdrop.enabled",
    "video.backdrop.zoom",
    "video.backdrop.blur",
    "video.backdrop.dim",
    "remember.enabled",
    "remember.position",
    "remember.speed",
    "remember.volume",
    "remember.aspect",
    "remember.rotation",
    "remember.zoom",
    "remember.pan",
    "history.enabled",
    "history.images",
    "history.image-seconds",
    "history.videos",
    "history.video-seconds",
    "history.video-percent",
    "history.count-paused",
    "history.heatmap",
    "history.heatmap-min-percent",
    "history.heatmap-per-play",
    "history.show-stats",
    "window.sidebar.animations",
    "window.sidebar.animation-ms",
    "video.controls.locked",
    "video.controls.x",
    "video.controls.y",
    "video.controls.width",
    "viewer.overlay-layout",
    "viewer.folder-end",
    "viewer.slideshow-delay",
    "viewer.slideshow-shuffle",
    "image.original-focus",
    "image.unlock-minimum-zoom",
    "image.zoom-step",
    "video.start-delay",
    "video.scaled-times",
    "video.app-volume",
    "image.expand-up-to-factor",
    "image.keep-fit",
    "image.fit",
    "image.smooth-scrolling",
    "image.scaling-filter",
    "image.smooth-upscaling",
    "image.zoom-indicator",
    "viewer.auto-hide-cursor",
    "viewer.blurred-background",
    "viewer.status-bar.shown",
    "viewer.status-bar.overlay-position",
    "video.svp.enabled",
    "video.svp.plugin-directory",
    "video.svp.fps.mode",
    "video.svp.fps.target",
    "video.svp.fps.minimum",
    "video.svp.fps.maximum",
    "video.svp.nvof",
    "video.svp.seek-bypass.enabled",
    "video.svp.seek-bypass.delay",
    "viewer.image-info-in-title",
];
/// How far a thumbnail size key moves each time, in pixels, and the range it is kept within.
const THUMBNAIL_STEP: i32 = 16;
const ITEM_SIZE_MIN: i32 = 32;
const ITEM_SIZE_MAX: i32 = 2048;

/// A tab as the IPC reports it: its id, its position, its folder, and whether it is the selected one.
pub struct TabInfo {
    pub id: u64,
    pub index: usize,
    pub path: Option<Location>,
    pub active: bool,
}

/// Whether the browse view lists folders at all, which is `browse.show-directories` other than `none`.
fn shows_directories(settings: &Settings) -> bool {
    settings.string("browse.show-directories") != "none"
}

/// Adds the stateful action `name` for the sort setting `key`, whose radio items in the sort menu choose it. Menu items
/// activate their action, and some pass the new value as a change of state, so both make the choice.
fn add_sort_action(window: &Window, settings: &Settings, name: &str, key: &'static str) {
    let action = gio::SimpleAction::new_stateful(name, Some(glib::VariantTy::STRING), &settings.string(key).to_variant());
    let choose = {
        let weak = window.downgrade();
        move |parameter: Option<&glib::Variant>| {
            if let (Some(window), Some(value)) = (weak.upgrade(), parameter.and_then(|value| value.get::<String>())) {
                window.choose_sort(key, &value);
            }
        }
    };
    action.connect_activate({
        let choose = choose.clone();
        move |_, parameter| choose(parameter)
    });
    action.connect_change_state(move |_, parameter| choose(parameter));
    // Guarded by the action itself (held by the window's action map): the handler ends on destroy
    // like the show-directories action's, instead of outliving every window on the shared Settings.
    let guard = action.downgrade();
    window.imp().action_guards.borrow_mut().push(settings.connect_guarded(key, guard, {
        let weak = window.downgrade();
        move |_| {
            if let Some(window) = weak.upgrade() {
                window.apply_sort_settings();
            }
        }
    }));
    window.add_action(&action);
}

/// Adds the sort menu's "Show Directories" checkbox, which turns the listing of folders on or off.
fn add_show_directories_action(window: &Window, settings: &Settings) {
    let action = gio::SimpleAction::new_stateful("show-directories", None, &shows_directories(settings).to_variant());
    action.connect_activate({
        let settings = settings.clone();
        move |_, _| {
            // Turning folders back on lists them first-last, the default.
            let value = if shows_directories(&settings) { "none" } else { "first-last" };
            let _ = settings.set_string("browse.show-directories", value);
        }
    });
    let weak = action.downgrade();
    let guard = weak.clone();
    window.imp().action_guards.borrow_mut().push(settings.connect_guarded("browse.show-directories", guard, {
        move |settings| {
            if let Some(action) = weak.upgrade() {
                let state = shows_directories(settings).to_variant();
                if action.state().as_ref() != Some(&state) {
                    action.set_state(&state);
                }
            }
        }
    }));
    window.add_action(&action);
}

/// The folder a new window opens at, from the `start.location` setting. Falls back to the home folder
/// when the chosen folder is unset or no longer exists.
fn start_location(settings: &Settings) -> Location {
    let path = match settings.string("start.location").as_str() {
        "last" => Location::from_stored(&settings.string("start.last-directory")),
        "root" => Location::local("/"),
        "specific" => Location::from_stored(&settings.string("start.directory")),
        _ => Location::local(glib::home_dir()),
    };
    // A remote place is not waited on here: its listing says if it cannot be read.
    if !path.is_local() || crate::fs::known_dir(&path) == Some(true) { path } else { Location::local(glib::home_dir()) }
}

/// Saves whether the window is maximized and, if it is not, its size. A maximized window is as big as
/// the screen, so the size kept is the one from before it was maximized.
fn save_window_state(window: &Window, settings: &Settings) {
    if settings.string("start.location") == "last" {
        if let Some(path) = window.current_path() {
            let _ = settings.set_string("start.last-directory", &path.to_stored());
            let file = window.selected_file().map(|name| path.join(name).to_stored());
            let _ = settings.set_string("start.last-file", file.as_deref().unwrap_or(""));
        }
    }
    let _ = settings.set_int("window.sidebar.width", window.imp().split.user_sidebar_width().unwrap_or(-1));
    let maximized = window.is_maximized();
    let _ = settings.set_boolean("window.maximized", maximized);
    if !maximized && window.width() > 0 && window.height() > 0 {
        let _ = settings.set_int("window.width", window.width());
        let _ = settings.set_int("window.height", window.height());
    }
    save_playlist_layout(window, settings);
    if let Some(width) = window.imp().chat_split.user_sidebar_width() {
        let _ = settings.set_int("window.chat-width", width);
    }
}

/// Saves the playlist's layout: whether it is shown and how wide it is beside the page, and whether it is in a window of
/// its own, with that window's size.
fn save_playlist_layout(window: &Window, settings: &Settings) {
    let imp = window.imp();
    let _ = settings.set_boolean("playlist.shown", imp.playlist_shown.get());
    if let Some(width) = window.active_playlist_split().user_sidebar_width() {
        let _ = settings.set_int("playlist.width", width);
    }
    let detached = imp.playlist_window.borrow().clone();
    let _ = settings.set_boolean("playlist.detached", detached.is_some());
    if let Some(detached) = &detached {
        save_playlist_window_size(detached, settings);
    }
}

/// Saves the size of the window the playlist is in, while it is shown.
fn save_playlist_window_size(window: &adw::Window, settings: &Settings) {
    if window.width() > 0 && window.height() > 0 {
        let _ = settings.set_int("playlist.window.width", window.width());
        let _ = settings.set_int("playlist.window.height", window.height());
    }
}

/// How long the window must stay unchanged before its state is saved.
const WINDOW_SAVE_DELAY_MS: u64 = 400;

/// Saves the window state once it has stopped changing for `WINDOW_SAVE_DELAY_MS`. A new change
/// restarts the wait.
/// The name of the item in `parent` that leads to `folder`, if `folder` is inside `parent`.
fn child_toward(parent: &Location, folder: &Location) -> Option<String> {
    let child = folder.enclosing().find(|at| at.parent().as_ref() == Some(parent))?;
    child.file_name()?.to_str().map(str::to_owned)
}

fn schedule_window_save(window: &Window, settings: &Settings, pending: &Rc<Cell<Option<glib::SourceId>>>) {
    if let Some(id) = pending.take() {
        id.remove();
    }
    let weak = window.downgrade();
    let settings = settings.clone();
    let slot = pending.clone();
    let id = glib::timeout_add_local_once(std::time::Duration::from_millis(WINDOW_SAVE_DELAY_MS), move || {
        slot.set(None);
        if let Some(window) = weak.upgrade() {
            save_window_state(&window, &settings);
        }
    });
    pending.set(Some(id));
}

/// The state a tab keeps while it is not the active one.
#[derive(Clone, Default)]
struct TabState {
    path: Option<Location>,
    history: Vec<Location>,
    selections: Vec<Option<String>>,
    index: usize,
    tree: TreeSnapshot,
}

/// Gives `browse` the info fields the settings list, skipping names it does not know.
fn set_info_fields_from(settings: &Settings, browse: &BrowseView) {
    let fields: Vec<InfoField> = settings.strv("browse.info.fields").iter().filter_map(|key| InfoField::from_key(key)).collect();
    browse.set_info_fields(&fields);
}

/// The id of the tab on `page`, stored as the name of its child.
fn tab_id(page: &adw::TabPage) -> Option<u64> {
    page.child().widget_name().parse().ok()
}

/// Titles a tab page with its folder's name and icon, and its tooltip with the folder's full path.
fn label_page(page: &adw::TabPage, path: &Location) {
    page.set_title(&folder_name(path));
    page.set_icon(Some(&gio::ThemedIcon::new("folder-symbolic")));
    page.set_tooltip(&path.to_stored());
}

/// The name shown for a folder in a tab title.
fn folder_name(path: &Location) -> String {
    path.file_name().map_or_else(|| path.display(), |name| name.to_string_lossy().into_owned())
}

/// How much of the tree a navigation reveals.
#[derive(Clone, Copy)]
enum Reveal {
    /// Expand to the folder and into it.
    Expand,
    /// Expand to the folder's parents and select it, leaving the folder itself as it is.
    SelectOnly,
}

/// A leading `~` in typed input means the home directory.
fn expand_home(text: &str) -> String {
    match text.strip_prefix('~') {
        Some(rest) => format!("{}{rest}", glib::home_dir().display()),
        None => text.to_owned(),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::path::{Path, PathBuf};
    use std::fs;

    /// Pumps the main context until `cond` holds, failing after five seconds.
    fn wait_for(what: &str, mut cond: impl FnMut() -> bool) {
        let ctx = glib::MainContext::default();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !cond() {
            assert!(std::time::Instant::now() < deadline, "timed out waiting for: {what}");
            if !ctx.iteration(false) {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }
    }

    /// The path bar's segment button whose tooltip is `path`.
    fn segment_button(bar: &PathBar, path: &Path) -> gtk::Button {
        let segments = &bar.imp().segments;
        let mut child = segments.first_child();
        while let Some(widget) = child {
            let button = widget.last_child().and_downcast::<gtk::Button>().unwrap();
            if button.tooltip_text().as_deref() == Some(path.file_name().unwrap().to_str().unwrap()) {
                return button;
            }
            child = widget.next_sibling();
        }
        panic!("no segment for {}", path.display());
    }


    /// The context menu actions act on the path they are given.
    fn context_actions_work(app: &adw::Application, settings: &Settings) {
        let root = std::env::temp_dir().join(format!("rsimgv-context-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("docs")).unwrap();

        let window = Window::new(app, settings);
        let tabs = window.imp().tab_view.clone();
        let before = tabs.n_pages();
        let folder = root.join("docs").to_string_lossy().into_owned().to_variant();
        gtk::prelude::WidgetExt::activate_action(&window, "win.open-in-new-tab", Some(&folder)).expect("open in a new tab");
        assert_eq!(tabs.n_pages(), before + 1, "a folder opens in a new tab");
        assert_ne!(window.current_path(), Some(crate::vfs::Location::local(root.join("docs"))), "a background tab leaves the current folder alone");

        gtk::prelude::WidgetExt::activate_action(&window, "win.open-path", Some(&root.to_string_lossy().into_owned().to_variant())).expect("open folder");
        assert_eq!(window.current_path(), Some(crate::vfs::Location::local(&root)), "open navigates to the folder");

        window.destroy();
        let _ = fs::remove_dir_all(&root);
    }

    /// The properties action opens a dialog for the item under the cursor, for the marked items when there are some,
    /// and for the folder when it holds nothing to point at.
    fn properties_open_for_the_selection(app: &adw::Application, settings: &Settings) {
        let root = std::env::temp_dir().join(format!("rsimgv-properties-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("empty")).unwrap();
        fs::write(root.join("one.png"), "x").unwrap();
        fs::write(root.join("two.png"), "x").unwrap();

        let window = Window::new(app, settings);
        window.present();
        assert!(window.navigate(&crate::vfs::Location::local(&root)));
        let browse = window.active_browse().expect("a browse view");
        wait_for("the folder listed", || browse.item_count() == 3);
        let open_dialog = || adw::prelude::AdwApplicationWindowExt::visible_dialog(&window);
        assert!(open_dialog().is_none());

        browse.select_named("one.png");
        assert_eq!(window.properties_targets(), vec![root.join("one.png")], "the item under the cursor");
        gtk::prelude::WidgetExt::activate_action(&window, "browse.properties", None).expect("the properties action");
        wait_for("the dialog", || open_dialog().is_some());
        assert_eq!(adw::prelude::AdwDialogExt::title(&open_dialog().unwrap()), "Properties");
        adw::prelude::AdwDialogExt::close(&open_dialog().unwrap());
        wait_for("the dialog closing", || open_dialog().is_none());

        browse.select_all();
        assert_eq!(window.properties_targets().len(), 3, "the marked items");
        gtk::prelude::WidgetExt::activate_action(&window, "win.show-properties-of", Some(&vec![root.join("one.png").to_string_lossy().into_owned(), root.join("two.png").to_string_lossy().into_owned()].to_variant()))
            .expect("the properties of several items");
        wait_for("the dialog for several", || open_dialog().is_some());
        adw::prelude::AdwDialogExt::close(&open_dialog().unwrap());
        wait_for("the dialog closing again", || open_dialog().is_none());

        window.destroy();
        let _ = fs::remove_dir_all(&root);
    }

    /// Each tab keeps its own folder and history; switching tabs shows the one chosen.
    fn tabs_keep_their_own_state(app: &adw::Application, settings: &Settings) {
        let root = std::env::temp_dir().join(format!("rsimgv-tabs-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("alpha")).unwrap();
        fs::create_dir_all(root.join("gamma")).unwrap();

        let window = Window::new(app, settings);
        let tabs = window.imp().tab_view.clone();
        let first = tabs.nth_page(0);
        window.navigate(&crate::vfs::Location::local(&root.join("alpha")));
        window.open_tab(&crate::vfs::Location::local(&root.join("gamma")));
        assert_eq!(tabs.n_pages(), 2, "a second tab is open");
        assert_eq!(window.current_path(), Some(crate::vfs::Location::local(root.join("gamma"))), "the new tab shows its folder");

        tabs.set_selected_page(&first);
        assert_eq!(window.current_path(), Some(crate::vfs::Location::local(root.join("alpha"))), "the first tab shows its own folder");
        assert_eq!(window.imp().path_bar.path(), Some(crate::vfs::Location::local(root.join("alpha"))));
        assert_eq!(window.imp().navigation.location(), Some(crate::vfs::Location::local(root.join("alpha"))), "and its history");

        let second = tabs.nth_page(1);
        tabs.set_selected_page(&second);
        assert_eq!(window.current_path(), Some(crate::vfs::Location::local(root.join("gamma"))), "the second tab shows its folder again");
        assert_eq!(window.imp().navigation.location(), Some(crate::vfs::Location::local(root.join("gamma"))));

        window.destroy();
        let _ = fs::remove_dir_all(&root);
    }

    /// Stepping past a folder's last item goes on to the next folder's first, and back past its first to the previous
    /// folder's last, while the setting asks for it.
    fn viewer_steps_between_folders(app: &adw::Application, settings: &Settings) {
        let root = std::env::temp_dir().join(format!("rsimgv-folder-end-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let (alpha, gamma) = (root.join("alpha"), root.join("gamma"));
        let pixbuf = gtk::gdk_pixbuf::Pixbuf::new(gtk::gdk_pixbuf::Colorspace::Rgb, false, 8, 8, 8).unwrap();
        for folder in [&alpha, &gamma] {
            fs::create_dir_all(folder).unwrap();
            for name in ["one.png", "two.png"] {
                pixbuf.savev(folder.join(name), "png", &[]).unwrap();
            }
        }

        settings.set_string("viewer.folder-end", "next-folder").unwrap();
        let window = Window::new(app, settings);
        window.navigate(&crate::vfs::Location::local(&alpha));
        let browse = window.active_browse().unwrap();
        wait_for("the first folder to list", || browse.media_paths().len() == 2);
        window.open_viewer(&browse, &crate::vfs::Location::local(&alpha.join("two.png")));
        let viewer = window.imp().viewer.clone();

        viewer.step(true);
        wait_for("the next folder's first item", || {
            window.current_path().as_ref() == Some(&crate::vfs::Location::local(&gamma)) && viewer.shown_item().map(|item| item.path) == Some(crate::vfs::Location::local(gamma.join("one.png")))
        });
        assert!(window.viewer_is_open(), "the viewer stays open");

        viewer.step(false);
        wait_for("the previous folder's last item", || {
            window.current_path().as_ref() == Some(&crate::vfs::Location::local(&alpha)) && viewer.shown_item().map(|item| item.path) == Some(crate::vfs::Location::local(alpha.join("two.png")))
        });

        settings.reset("viewer.folder-end");
        viewer.step(true);
        assert_eq!(window.current_path().as_ref(), Some(crate::vfs::Location::local(&alpha)).as_ref(), "stopping stays in the folder");
        window.destroy();
        let _ = fs::remove_dir_all(&root);
    }

    /// The menu's column toggles show and hide the columns, and "Reveal in browser" shows the item's folder.
    fn playlist_menu_actions(app: &adw::Application, settings: &Settings) {
        let root = std::env::temp_dir().join(format!("rsimgv-reveal-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let (alpha, gamma) = (root.join("alpha"), root.join("gamma"));
        let pixbuf = gtk::gdk_pixbuf::Pixbuf::new(gtk::gdk_pixbuf::Colorspace::Rgb, false, 8, 8, 8).unwrap();
        for folder in [&alpha, &gamma] {
            fs::create_dir_all(folder).unwrap();
            pixbuf.savev(folder.join("one.png"), "png", &[]).unwrap();
        }

        let window = Window::new(app, settings);
        let panel = window.imp().playlist_panel.get().unwrap();
        for (index, (key, action, _, _, _)) in crate::ui::playlist_panel::COLUMNS.into_iter().enumerate() {
            let before = settings.boolean(key);
            panel.content().activate_action(&format!("win.{action}"), None).unwrap();
            assert_eq!(settings.boolean(key), !before, "the toggle changes the setting for {key}");
            assert_eq!(panel.column_shown(index as u32), !before, "the toggle changes the column for {key}");
            panel.content().activate_action(&format!("win.{action}"), None).unwrap();
            assert_eq!(panel.column_shown(index as u32), before, "the toggle changes the column back for {key}");
        }

        window.navigate(&crate::vfs::Location::local(&gamma));
        let browse = window.active_browse().unwrap();
        wait_for("the folder to list", || browse.media_paths().len() == 1);
        window.open_viewer(&browse, &crate::vfs::Location::local(&gamma.join("one.png")));
        assert!(window.viewer_is_open(), "the viewer is open before revealing");
        gio::prelude::ActionGroupExt::activate_action(&window, "reveal-path", Some(&alpha.join("one.png").to_string_lossy().to_variant()));
        assert!(!window.viewer_is_open(), "revealing leaves the viewer");
        assert_eq!(window.current_path().as_ref(), Some(crate::vfs::Location::local(&alpha)).as_ref(), "revealing shows the item's folder");
        window.destroy();
        let _ = fs::remove_dir_all(&root);
    }

    /// The toggle key goes between the browse view and the viewer, keeping the picture or video active in both.
    fn viewer_toggle_keeps_the_item(app: &adw::Application, settings: &Settings) {
        let root = std::env::temp_dir().join(format!("rsimgv-toggle-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let alpha = root.join("alpha");
        fs::create_dir_all(&alpha).unwrap();
        let pixbuf = gtk::gdk_pixbuf::Pixbuf::new(gtk::gdk_pixbuf::Colorspace::Rgb, false, 8, 8, 8).unwrap();
        for name in ["one.png", "two.png"] {
            pixbuf.savev(alpha.join(name), "png", &[]).unwrap();
        }

        let window = Window::new(app, settings);
        window.navigate(&crate::vfs::Location::local(&alpha));
        let browse = window.active_browse().unwrap();
        let viewer = window.imp().viewer.clone();
        let shows = |path: &Path| viewer.shown_item().is_some_and(|item| item.path.as_local_path() == Some(path));
        let loads = Rc::new(Cell::new(0));
        viewer.connect_item_changed({
            let loads = loads.clone();
            move |_, _| loads.set(loads.get() + 1)
        });
        wait_for("the folder to list", || browse.media_paths().len() == 2);

        browse.select_named("one.png");
        window.toggle_viewer();
        wait_for("the selected item in the viewer", || shows(&alpha.join("one.png")));
        assert!(window.viewer_is_open(), "the toggle opens the viewer");

        // The viewer moves, and the browse view follows it. Toggling back and forth keeps the same item.
        viewer.step(true);
        wait_for("the next item", || shows(&alpha.join("two.png")) && browse.selected_name().as_deref() == Some("two.png"));
        let loaded = loads.get();
        window.toggle_viewer();
        assert!(!window.viewer_is_open(), "the toggle returns to browsing");
        assert_eq!(browse.selected_name().as_deref(), Some("two.png"), "the item stays selected");
        assert!(shows(&alpha.join("two.png")), "the item stays loaded while the viewer is hidden");
        window.toggle_viewer();
        wait_for("the same item when the viewer comes back", || shows(&alpha.join("two.png")));
        assert!(window.viewer_is_open(), "the toggle opens the viewer again");
        assert_eq!(loads.get(), loaded, "coming back does not load the item again");

        window.destroy();
        let _ = fs::remove_dir_all(&root);
    }

    /// The viewer goes through the playlist without the folder shown, or the item selected in it, having any part in it.
    fn playlist_plays_apart_from_browsing(app: &adw::Application, settings: &Settings) {
        let root = std::env::temp_dir().join(format!("rsimgv-playlist-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let (alpha, gamma) = (root.join("alpha"), root.join("gamma"));
        let pixbuf = gtk::gdk_pixbuf::Pixbuf::new(gtk::gdk_pixbuf::Colorspace::Rgb, false, 8, 8, 8).unwrap();
        for folder in [&alpha, &gamma] {
            fs::create_dir_all(folder).unwrap();
            for name in ["one.png", "two.png"] {
                pixbuf.savev(folder.join(name), "png", &[]).unwrap();
            }
        }
        fs::write(alpha.join("notes.txt"), "").unwrap();
        playlist::with(|list| list.clear());

        // Looping and moving on to other folders are for folders, and do not apply here.
        settings.set_string("viewer.folder-end", "next-folder").unwrap();
        let window = Window::new(app, settings);
        let panel = window.imp().playlist_panel.get().unwrap();
        let viewer = window.imp().viewer.clone();
        window.navigate(&crate::vfs::Location::local(&alpha));
        let browse = window.active_browse().unwrap();
        wait_for("the folder to list", || browse.media_paths().len() == 2);
        let shows = |path: &Path| viewer.shown_item().is_some_and(|item| item.path.as_local_path() == Some(path));
        let len = || playlist::with(|list| list.len());
        let current = || playlist::with(|list| list.current());

        window.play_playlist();
        assert!(!window.viewer_is_open(), "an empty playlist has nothing to show");

        // The key adds the item under the cursor, or a whole folder, and takes them off again.
        browse.select_named("one.png");
        window.toggle_in_playlist();
        wait_for("the item to be added", || len() == 1);
        assert!(playlist::contains(&crate::vfs::Location::local(&alpha.join("one.png"))));
        assert_eq!(panel.row_count(), 1);
        window.toggle_in_playlist();
        assert_eq!(len(), 0, "the key takes it off again");
        assert_eq!(panel.row_count(), 0);
        window.add_to_playlist_later(vec![crate::vfs::Location::local(alpha.join("notes.txt"))], false);
        window.add_to_playlist_later(vec![crate::vfs::Location::local(alpha.join("one.png")), crate::vfs::Location::local(gamma.clone())], false);
        wait_for("the item and the folder to be added", || len() == 3);
        assert_eq!(playlist::with(|list| list.order().to_vec()), [alpha.join("one.png"), gamma.join("one.png"), gamma.join("two.png")]);
        window.add_to_playlist_later(vec![crate::vfs::Location::local(gamma.clone())], true);
        wait_for("the folder to be taken off", || len() == 1);
        window.add_to_playlist_later(vec![crate::vfs::Location::local(gamma.clone())], false);
        wait_for("the folder to be added again", || len() == 3);
        assert_eq!(panel.row_count(), 3);

        // Playing shows the playlist, and the browse view stays as it was.
        browse.select_named("two.png");
        assert!(!playlist::with(|list| list.is_played(&crate::vfs::Location::local(&alpha.join("one.png")))), "nothing played yet");
        window.play_playlist();
        assert!(window.viewer_is_open() && window.imp().playlist_playing.get());
        wait_for("the first item", || shows(&alpha.join("one.png")));
        assert!(playlist::with(|list| list.is_played(&crate::vfs::Location::local(&alpha.join("one.png")))), "the item shown is marked played");
        assert_eq!(browse.selected_name().as_deref(), Some("two.png"), "the selection stays");

        window.step_playlist(true);
        wait_for("the next item", || shows(&gamma.join("one.png")));
        assert_eq!(window.current_path().as_ref(), Some(crate::vfs::Location::local(&alpha)).as_ref(), "the folder stays");
        assert_eq!(browse.selected_name().as_deref(), Some("two.png"), "the selection stays");
        assert_eq!(current(), Some(1));

        // The toggle leaves the playlist item loaded and brings back the same one.
        window.toggle_viewer();
        assert!(!window.viewer_is_open(), "the toggle returns to browsing");
        assert!(shows(&gamma.join("one.png")), "the playlist item stays loaded");
        window.toggle_viewer();
        wait_for("the playlist item when the viewer comes back", || shows(&gamma.join("one.png")));
        assert!(window.viewer_is_open() && window.imp().playlist_playing.get(), "the toggle brings the playlist back");
        assert_eq!(current(), Some(1), "the playlist stays on its item");

        // The viewer's own steps follow the playlist, stop at its end and leave the current item right.
        viewer.step(true);
        wait_for("the viewer's step", || shows(&gamma.join("two.png")) && current() == Some(2));
        viewer.step(true);
        assert_eq!(window.current_path().as_ref(), Some(crate::vfs::Location::local(&alpha)).as_ref(), "the end of the playlist goes to no other folder");
        // The keys go round the ends.
        window.step_playlist(true);
        wait_for("going round the end", || shows(&alpha.join("one.png")));
        window.step_playlist(false);
        wait_for("going round the start", || shows(&gamma.join("two.png")));
        window.jump_playlist(false);
        wait_for("the first item", || shows(&alpha.join("one.png")));

        // A change to the folder's items does not reach the viewer.
        browse.emit_by_name::<()>("listing-changed", &[]);
        wait_for("the viewer to keep its items", || shows(&alpha.join("one.png")));
        window.step_playlist(true);
        wait_for("the playlist's next item", || shows(&gamma.join("one.png")));

        // Taking the item shown off the playlist shows the next one.
        window.remove_from_playlist(&[crate::vfs::Location::local(gamma.join("one.png"))]);
        wait_for("the item after it", || shows(&gamma.join("two.png")));
        assert_eq!(len(), 2);

        // Closing goes back to the folder as it was, and the folder's own viewing still works.
        window.close_viewer();
        assert!(!window.imp().playlist_playing.get());
        assert_eq!(window.imp().viewer_open.get(), false);
        assert_eq!(browse.selected_name().as_deref(), Some("two.png"));
        // The toggle still goes back to the playlist, where it was left, rather than to the folder's selection.
        window.toggle_viewer();
        wait_for("the playlist after closing", || shows(&gamma.join("two.png")));
        assert!(window.viewer_is_open() && window.imp().playlist_playing.get());
        window.close_viewer();
        window.open_viewer(&browse, &crate::vfs::Location::local(&alpha.join("two.png")));
        assert!(!window.imp().playlist_playing.get());
        wait_for("the folder's item", || shows(&alpha.join("two.png")));
        // A key jumps from there to the playlist, where it was left, and the folder's item goes.
        window.step_playlist(true);
        assert!(window.imp().playlist_playing.get());
        wait_for("the item it was left on", || shows(&gamma.join("two.png")));
        // A move in the panel keeps the item shown, at its new place.
        assert_eq!(current(), Some(1));
        gtk::prelude::WidgetExt::activate_action(&window, "win.playlist-move", Some(&(1u32, 0u32).to_variant())).unwrap();
        assert_eq!(playlist::with(|list| list.order().to_vec()), [gamma.join("two.png"), alpha.join("one.png")]);
        assert_eq!(current(), Some(0));
        assert!(shows(&gamma.join("two.png")));

        // The files in each format hold the playlist, and loading one brings it back.
        for name in ["list.m3u8", "list.m3u", "list.pls", "list.xspf"] {
            let file = root.join(name);
            window.write_playlist_file(crate::vfs::Location::local(file.clone()));
            wait_for("the file to be written", || file.exists());
            let read = read_playlist_file(&crate::vfs::Location::local(&file)).unwrap();
            assert_eq!(read.paths, [gamma.join("two.png"), alpha.join("one.png")], "{name}");
        }
        window.write_playlist_file(crate::vfs::Location::local(root.join("bare")));
        wait_for("a name with no extension to become XSPF", || root.join("bare.xspf").exists());

        // Saved as it changes, and read back when the app starts.
        let saved = playlist::with(|list| list.clone());
        playlist::load();
        assert_eq!(playlist::with(|list| list.clone()), saved);

        // Emptying it while it shows goes back to browsing.
        playlist::with(|list| list.clear());
        window.playlist_changed();
        assert!(!window.viewer_is_open());
        assert!(!window.imp().playlist_playing.get());

        window.load_playlist_file(crate::vfs::Location::local(root.join("list.xspf")));
        wait_for("the file to load", || len() == 2);
        assert_eq!(panel.row_count(), 2);
        fs::write(root.join("web.m3u"), "https://example.com/a.mp4\n/somewhere/song.mp3\n/somewhere/clip.mp4\n").unwrap();
        let read = read_playlist_file(&crate::vfs::Location::local(&root.join("web.m3u"))).unwrap();
        assert_eq!((read.paths, read.skipped), (vec![crate::vfs::Location::local("/somewhere/clip.mp4")], 2));

        playlist::with(|list| list.clear());
        window.playlist_changed();
        settings.reset("viewer.folder-end");
        window.destroy();
        let _ = fs::remove_file(playlist::file());
        let _ = fs::remove_file(crate::settings::config_path().with_file_name("playlist.m3u8"));
        let _ = fs::remove_dir_all(&root);
    }

    /// Replacing the playlist while the viewer shows one of its items, from the folder, leaves that
    /// item loaded, and playing the playlist then links it without loading it again: the viewer's
    /// own steps and the playlist's follow the playlist from there. Replacing it with the queue it
    /// already holds changes nothing.
    fn playlist_replace_links_the_showing_item(app: &adw::Application, settings: &Settings) {
        let root = std::env::temp_dir().join(format!("rsimgv-playlist-replace-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let (alpha, gamma) = (root.join("alpha"), root.join("gamma"));
        let pixbuf = gtk::gdk_pixbuf::Pixbuf::new(gtk::gdk_pixbuf::Colorspace::Rgb, false, 8, 8, 8).unwrap();
        for folder in [&alpha, &gamma] {
            fs::create_dir_all(folder).unwrap();
            for name in ["one.png", "two.png"] {
                pixbuf.savev(folder.join(name), "png", &[]).unwrap();
            }
        }
        playlist::with(|list| list.clear());

        let window = Window::new(app, settings);
        let viewer = window.imp().viewer.clone();
        window.navigate(&crate::vfs::Location::local(&alpha));
        let browse = window.active_browse().unwrap();
        wait_for("the folder to list", || browse.media_paths().len() == 2);
        let shows = |path: &Path| viewer.shown_item().is_some_and(|item| item.path.as_local_path() == Some(path));
        let current = || playlist::with(|list| list.current());
        let loads = Rc::new(Cell::new(0));
        viewer.connect_item_changed({
            let loads = loads.clone();
            move |_, _| loads.set(loads.get() + 1)
        });

        // The folder's item is showing, not the playlist's.
        window.open_viewer(&browse, &crate::vfs::Location::local(&alpha.join("one.png")));
        assert!(window.viewer_is_open() && !window.imp().playlist_playing.get());
        wait_for("the folder's item", || shows(&alpha.join("one.png")));
        let loaded = loads.get();

        // A changed queue replaces the playlist in one change, aligned to the showing item, and
        // leaves both the item and its loading alone.
        let queue = || vec![
            crate::vfs::Location::local(&gamma.join("two.png")),
            crate::vfs::Location::local(&alpha.join("one.png")),
            crate::vfs::Location::local(&gamma.join("one.png")),
        ];
        assert_eq!(window.playlist_replace(queue(), Some(1)), (3, Some(1), true));
        assert!(shows(&alpha.join("one.png")), "the showing item stays");
        assert_eq!(loads.get(), loaded, "replacing the playlist does not load anything");
        assert!(!window.imp().playlist_playing.get(), "the folder's viewing is untouched until the playlist plays");

        // Playing the playlist links the showing item to it without loading it again.
        window.play_playlist();
        assert!(window.viewer_is_open() && window.imp().playlist_playing.get());
        assert!(shows(&alpha.join("one.png")));
        assert_eq!(current(), Some(1));
        assert_eq!(loads.get(), loaded, "linking the showing item does not load it again");

        // The viewer's steps and the playlist's follow the playlist, not the folder.
        viewer.step(true);
        wait_for("the playlist's next item", || shows(&gamma.join("one.png")) && current() == Some(2));
        window.step_playlist(false);
        wait_for("the playlist's previous item", || shows(&alpha.join("one.png")) && current() == Some(1));

        // The same queue again changes no item, and playing the playlist is still a no-op.
        let loaded = loads.get();
        assert_eq!(window.playlist_replace(queue(), Some(1)), (3, Some(1), false));
        window.play_playlist();
        assert!(shows(&alpha.join("one.png")));
        assert_eq!(loads.get(), loaded);

        playlist::with(|list| list.clear());
        window.playlist_changed();
        window.destroy();
        let _ = fs::remove_file(playlist::file());
        let _ = fs::remove_dir_all(&root);
    }

    /// Selecting an item in a folder that is still listing -- as a host call opening a file in a folder it
    /// has just navigated to does -- does not fail for want of a model: the selection is arranged for when
    /// the folder lists, and lands then. An item listing brings no such luck to is still no item at all.
    fn select_while_listing_selects_once_listed(app: &adw::Application, settings: &Settings) {
        let root = std::env::temp_dir().join(format!("rsimgv-select-listing-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let alpha = root.join("alpha");
        fs::create_dir_all(&alpha).unwrap();
        let pixbuf = gtk::gdk_pixbuf::Pixbuf::new(gtk::gdk_pixbuf::Colorspace::Rgb, false, 8, 8, 8).unwrap();
        for name in ["one.png", "two.png"] {
            pixbuf.savev(alpha.join(name), "png", &[]).unwrap();
        }

        let window = Window::new(app, settings);
        window.navigate(&crate::vfs::Location::local(&alpha));
        let browse = window.active_browse().unwrap();
        let id = window.tab_id_at(window.current_index().unwrap()).unwrap();
        // Nothing has been pumped since the navigation, so the listing has not landed: there is no model
        // to select in yet, but the folder is on its way.
        assert!(browse.is_loading(), "the folder is still listing");
        assert_eq!(window.select_in_tab(id, "two.png"), Some("two.png".to_owned()));
        wait_for("the selection to land once listed", || browse.selected_name().as_deref() == Some("two.png"));
        assert_eq!(window.select_in_tab(id, "nope.png"), None, "an item that is not there is still refused");

        window.destroy();
        let _ = fs::remove_dir_all(&root);
    }

    /// While folders remember their sorts the sort menu changes only the folder shown, and the others use the default.
    fn folders_remember_their_sorts(app: &adw::Application, settings: &Settings) {
        let root = std::env::temp_dir().join(format!("rsimgv-sorts-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("alpha")).unwrap();
        fs::create_dir_all(root.join("gamma")).unwrap();
        let (alpha, gamma) = (root.join("alpha"), root.join("gamma"));

        let window = Window::new(app, settings);
        window.navigate(&crate::vfs::Location::local(&alpha));
        let browse = window.active_browse().unwrap();
        let menu_state = |key: &str| window.lookup_action(key).unwrap().state().unwrap().get::<String>().unwrap();
        assert_eq!(browse.sort_by(), "filename", "a folder starts with the default");

        settings.set_boolean("browse.sort.remember-per-folder", true).unwrap();
        window.choose_sort("browse.sort.by", "size");
        assert_eq!(browse.sort_by(), "size", "the folder shown takes the choice");
        assert_eq!(menu_state("sort-by"), "size", "and the menu shows it");
        assert_eq!(settings.string("browse.sort.by"), "filename", "the default stays as it was");

        window.navigate(&crate::vfs::Location::local(&gamma));
        assert_eq!(browse.sort_by(), "filename", "another folder uses the default");
        assert_eq!(menu_state("sort-by"), "filename");
        window.navigate(&crate::vfs::Location::local(&alpha));
        assert_eq!(browse.sort_by(), "size", "coming back brings the folder's own sort");

        settings.set_string("browse.sort.by", "type").unwrap();
        assert_eq!(browse.sort_by(), "size", "a remembered sort outranks the default");
        window.navigate(&crate::vfs::Location::local(&gamma));
        assert_eq!(browse.sort_by(), "type", "a folder without one follows the default");

        settings.set_boolean("browse.sort.remember-per-folder", false).unwrap();
        window.navigate(&crate::vfs::Location::local(&alpha));
        assert_eq!(browse.sort_by(), "type", "with remembering off, every folder uses the default");
        window.choose_sort("browse.sort.order", "descending");
        assert_eq!(settings.string("browse.sort.order"), "descending", "and the menu changes the default");
        assert_eq!(browse.sort_order(), "descending");

        settings.reset("browse.sort.by");
        settings.reset("browse.sort.order");
        settings.reset("browse.sort.remember-per-folder");
        window.destroy();
        let _ = fs::remove_file(crate::settings::config_path().with_file_name("folder_sort.yaml"));
        let _ = fs::remove_dir_all(&root);
    }

    /// A size change is saved shortly after it happens, without waiting for the window to close.
    fn size_change_is_saved_without_closing(app: &adw::Application, settings: &Settings) {
        let window = Window::new(app, settings);
        window.present();
        let ctx = glib::MainContext::default();
        let pump = |frames: u32| {
            for _ in 0..frames {
                while ctx.iteration(false) {}
                std::thread::sleep(std::time::Duration::from_millis(16));
            }
        };
        pump(60);
        let before = (window.width(), window.height());
        window.set_size_request(812, 520);
        pump(150);
        // The allocated size can be a little less than the size requested, so growth and the saved size are checked
        // against the window's own size.
        let grown = (window.width(), window.height());
        assert!(grown.0 > before.0 && grown.1 > before.1, "the window grew to the new size: {before:?} to {grown:?}");
        assert_eq!(settings.int("window.width"), grown.0, "the width is saved without closing");
        assert_eq!(settings.int("window.height"), grown.1, "the height is saved without closing");
        window.set_size_request(-1, -1);
        window.destroy();
    }

    /// Closing a window saves its size and that it is not maximized; a new window opens at that size.
    fn window_size_is_saved(app: &adw::Application, settings: &Settings) {
        let window = Window::new(&app, &settings);
        window.set_default_size(700, 450);
        window.present();
        let ctx = glib::MainContext::default();
        for _ in 0..60 {
            while ctx.iteration(false) {}
            std::thread::sleep(std::time::Duration::from_millis(16));
        }
        // The size saved is the size the window was allocated, which the display may make a little different
        // from the size asked for, so the saved size is checked against the window's own size.
        let (width, height) = (window.width(), window.height());
        window.close();
        assert_eq!(settings.int("window.width"), width, "the width is saved");
        assert_eq!(settings.int("window.height"), height, "the height is saved");
        assert!(!settings.boolean("window.maximized"), "an unmaximized window is saved as such");

        // A window opened afterwards starts at the saved size.
        let reopened = Window::new(&app, &settings);
        reopened.present();
        assert_eq!(reopened.default_width(), width);
        assert_eq!(reopened.default_height(), height);
        reopened.destroy();
    }

    pub(crate) fn run_scenarios() {
        let root = std::env::temp_dir().join(format!("rsimgv-window-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("alpha/beta")).unwrap();
        fs::create_dir_all(root.join("gamma")).unwrap();
        fs::write(root.join("file.txt"), "").unwrap();
        fs::create_dir_all(root.join("delta/epsilon")).unwrap();

        let app = adw::Application::builder().application_id("au.topher.rsimgv.Tests").build();
        // Windows may only be created once the application has started.
        gio::prelude::ApplicationExt::register(&app, gio::Cancellable::NONE).expect("register test application");
        let settings = crate::settings::open().expect("the settings open");
        tabs_keep_their_own_state(&app, &settings);
        folders_remember_their_sorts(&app, &settings);
        viewer_steps_between_folders(&app, &settings);
        viewer_toggle_keeps_the_item(&app, &settings);
        playlist_plays_apart_from_browsing(&app, &settings);
        playlist_replace_links_the_showing_item(&app, &settings);
        select_while_listing_selects_once_listed(&app, &settings);
        playlist_menu_actions(&app, &settings);
        context_actions_work(&app, &settings);
        properties_open_for_the_selection(&app, &settings);
        window_size_is_saved(&app, &settings);
        size_change_is_saved_without_closing(&app, &settings);
        let window = Window::new(&app, &settings);
        let imp = window.imp();

        // Every widget follows one navigation.
        assert!(window.navigate(&crate::vfs::Location::local(&root.join("alpha"))));
        assert_eq!(window.current_path(), Some(crate::vfs::Location::local(root.join("alpha"))));
        assert_eq!(imp.path_bar.path(), Some(crate::vfs::Location::local(root.join("alpha"))));
        assert_eq!(imp.navigation.location(), Some(crate::vfs::Location::local(root.join("alpha"))));
        wait_for("alpha listed in the browse view", || window.active_browse().is_some_and(|b| b.item_names() == ["beta"]));

        // Staying put is fine; a file is refused and changes nothing.
        assert!(window.navigate(&crate::vfs::Location::local(&root.join("alpha"))));
        assert!(!window.navigate(&crate::vfs::Location::local(&root.join("file.txt"))));
        assert_eq!(window.current_path(), Some(crate::vfs::Location::local(root.join("alpha"))));

        // A subfolder entered from the browse list.
        window.active_browse().expect("a browse view").activate(0);
        assert_eq!(window.current_path(), Some(crate::vfs::Location::local(root.join("alpha/beta"))));

        // A breadcrumb click in the path bar.
        segment_button(&imp.path_bar, &root.join("alpha")).emit_clicked();
        assert_eq!(window.current_path(), Some(crate::vfs::Location::local(root.join("alpha"))));

        // The history is now: home, alpha, alpha/beta, alpha. Back twice lands on alpha; forward returns to alpha/beta.
        imp.navigation.back();
        assert_eq!(window.current_path(), Some(crate::vfs::Location::local(root.join("alpha/beta"))), "back follows the history");
        imp.navigation.back();
        assert_eq!(window.current_path(), Some(crate::vfs::Location::local(root.join("alpha"))));
        imp.navigation.forward();
        assert_eq!(window.current_path(), Some(crate::vfs::Location::local(root.join("alpha/beta"))));

        // A typed path, then a typed path that is not a folder (the entry stays marked as an error).
        window.commit_entry(&root.join("gamma").to_string_lossy());
        assert_eq!(window.current_path(), Some(crate::vfs::Location::local(root.join("gamma"))));
        window.commit_entry(&root.join("missing").to_string_lossy());
        assert!(imp.location_entry.has_css_class("error"));
        assert_eq!(window.current_path(), Some(crate::vfs::Location::local(root.join("gamma"))));

        // A row selected in the tree, once the tree has listed it.
        window.navigate(&crate::vfs::Location::local(&root.join("gamma")));
        wait_for("alpha listed in the tree", || imp.tree.select_path(&crate::vfs::Location::local(&root.join("alpha"))));
        assert_eq!(window.current_path(), Some(crate::vfs::Location::local(root.join("alpha"))), "tree selection navigates");

        // Navigating reveals and selects the folder. Other folders stay expanded unless the setting is on.
        window.navigate(&crate::vfs::Location::local(&root.join("alpha/beta")));
        wait_for("beta selected", || imp.tree.selected_path() == Some(crate::vfs::Location::local(root.join("alpha/beta"))));
        assert!(imp.tree.is_expanded(&crate::vfs::Location::local(&root.join("alpha"))), "the path to the folder is expanded");
        window.navigate(&crate::vfs::Location::local(&root.join("gamma")));
        wait_for("gamma selected", || imp.tree.selected_path() == Some(crate::vfs::Location::local(root.join("gamma"))));
        assert!(imp.tree.is_expanded(&crate::vfs::Location::local(&root.join("alpha"))), "other folders stay expanded by default");

        // Picking a folder in the tree selects it without expanding it.
        wait_for("delta listed", || imp.tree.select_path(&crate::vfs::Location::local(&root.join("delta"))));
        assert_eq!(window.current_path(), Some(crate::vfs::Location::local(root.join("delta"))));
        assert!(!imp.tree.is_expanded(&crate::vfs::Location::local(&root.join("delta"))), "a selected folder is not expanded");

        imp.tree.set_collapse_on_navigate(true);
        window.navigate(&crate::vfs::Location::local(&root.join("alpha/beta")));
        wait_for("beta selected again", || imp.tree.selected_path() == Some(crate::vfs::Location::local(root.join("alpha/beta"))));
        window.navigate(&crate::vfs::Location::local(&root.join("gamma")));
        wait_for("gamma selected again", || imp.tree.selected_path() == Some(crate::vfs::Location::local(root.join("gamma"))));
        assert!(!imp.tree.is_expanded(&crate::vfs::Location::local(&root.join("alpha"))), "collapse-on-navigate closes other folders");
        imp.tree.set_collapse_on_navigate(false);

        // The header's buttons show and change the tree's root, without changing the folder shown.
        assert!(imp.filesystem_root_button.is_active(), "the tree starts at the filesystem root");
        imp.filesystem_home_button.set_active(true);
        assert_eq!(imp.tree.root_path(), Some(crate::vfs::Location::local(glib::home_dir())), "the home button roots the tree at the home folder");
        assert!(!imp.filesystem_root_button.is_active());
        assert_eq!(window.current_path(), Some(crate::vfs::Location::local(root.join("gamma"))), "changing the root is not a navigation");

        // A folder outside the root returns the tree to the filesystem root.
        imp.tree.set_root_path(&crate::vfs::Location::local(&root.join("alpha"))).unwrap();
        window.navigate(&crate::vfs::Location::local(&root.join("delta")));
        assert_eq!(imp.tree.root_path(), Some(crate::vfs::Location::local(PathBuf::from("/"))));
        assert!(imp.filesystem_root_button.is_active(), "the button follows the root");
        wait_for("delta selected in the new root", || imp.tree.selected_path() == Some(crate::vfs::Location::local(root.join("delta"))));

        let _ = fs::remove_dir_all(&root);
    }
}

/// What a binding or a caller passes an action: its value and target (`None` for the action's defaults), and the context
/// the binding is in. A caller that is not a binding, or a Global binding, has the action act where the focus is.
#[derive(Debug, Clone, Copy, Default)]
pub struct Call<'a> {
    pub value: Option<f64>,
    pub target: Option<&'a str>,
    pub context: Option<Scope>,
}

/// The value and target a catalogue action's GIO parameter carries: `(ds)` for both, `md` for a value, `s` for a target.
fn call_parameter(parameter: &glib::Variant) -> (Option<f64>, Option<String>) {
    if let Some((value, target)) = parameter.get::<(f64, String)>() {
        return (Some(value), Some(target));
    }
    if let Some(value) = parameter.get::<Option<f64>>() {
        return (value, None);
    }
    (None, parameter.get::<String>())
}

/// How many rows a page of the playlist or the folder tree is, for the page keys.
const LIST_PAGE: i32 = 10;

/// Adds an action named `name` to `map` that runs `run` on the window, if the window still exists.
/// A menu item that runs `action` on `path`.
fn path_menu_item(label: &str, action: &str, path: &Location) -> gio::MenuItem {
    menus::targeted(label, action, &path.to_stored().to_variant())
}

/// What a plugin event says of a location: its URI, and its path if it is local.
fn location_event(location: &Location) -> serde_json::Value {
    serde_json::json!({"path": location.as_local_path().map(|path| path.to_string_lossy()), "uri": location.uri()})
}

/// Pops up `menu` at (`x`, `y`) within `parent`.
fn popup_menu(parent: &gtk::Widget, menu: &gio::Menu, x: f64, y: f64) {
    let popover = gtk::PopoverMenu::from_model(Some(menu));
    popover.set_parent(parent);
    popover.set_has_arrow(false);
    popover.set_pointing_to(Some(&gtk::gdk::Rectangle::new(x as i32, y as i32, 0, 0)));
    // The menu activates its item's action after closing, so the popover must stay in the
    // widget tree until then or actions like `win.open-in-new-tab` aren't found.
    popover.connect_closed(|popover| {
        let popover = popover.clone();
        glib::idle_add_local_once(move || popover.unparent());
    });
    popover.popup();
}

/// The icon of a bookmark: the tree's own for the home folder and `/`, and a folder for anything else.
fn bookmark_icon(path: &Location) -> &'static str {
    if *path == Location::local(glib::home_dir()) {
        "user-home-symbolic"
    } else if *path == Location::local("/") {
        "drive-harddisk-symbolic"
    } else if !path.is_local() {
        "folder-remote-symbolic"
    } else {
        "folder-symbolic"
    }
}

/// The parts of the window the keyboard focus moves between.
#[derive(Clone, Copy, PartialEq, Eq)]
enum FocusPane {
    Tree,
    /// The viewer while it is open, else the browse view.
    Content,
    Playlist,
}

/// How long the line along the bottom of a pane the focus moved to stays up, and how long its name does.
const FOCUS_PULSE: std::time::Duration = std::time::Duration::from_millis(350);
/// The height of the accent line along the bottom of the active context, in pixels.
const CONTEXT_LINE_HEIGHT: i32 = 3;
const FOCUS_NOTICE: std::time::Duration = std::time::Duration::from_millis(1200);

/// Marks or unmarks `widget` as holding the active context, which the style sheet draws as a gradient along its bottom.
fn mark_active(widget: &gtk::Widget, active: bool) {
    if active {
        widget.add_css_class("active-context");
    } else {
        widget.remove_css_class("active-context");
    }
}

/// The widget that is marked as the active context: `widget` or the pane that holds it.
fn active_holder(widget: &gtk::Widget) -> Option<gtk::Widget> {
    let mut candidate = Some(widget.clone());
    while let Some(current) = candidate {
        if current.has_css_class("active-context") {
            return Some(current);
        }
        candidate = current.parent();
    }
    None
}

fn bound_action(map: &impl IsA<gio::ActionMap>, window: &glib::WeakRef<Window>, name: &str, run: fn(&Window)) {
    let action = gio::SimpleAction::new(name, None);
    let window = window.clone();
    action.connect_activate(move |_, _| {
        if let Some(window) = window.upgrade() {
            run(&window);
        }
    });
    map.add_action(&action);
}

/// The items of a context menu for playlist changes to the item at `path`, with `targets` items being acted on: a lone
/// file gets the one that applies to it, and a folder or several items, which may be partly in the playlist, get both.
/// The duration of the file at `path` in milliseconds, from its metadata if that is known, or -1 if it is not. Items of
/// unknown length sort first.
fn duration_millis(info: &MediaInfo, path: &Location) -> i64 {
    let metadata = stamp(path).and_then(|(mtime, size)| info.get(path, mtime, size));
    metadata.and_then(|metadata| metadata.duration).map_or(-1, |seconds| (seconds * 1000.0).round() as i64)
}

fn playlist_menu_items(path: &Location, is_dir: bool, targets: usize) -> Vec<(&'static str, &'static str)> {
    let add = ("Add to Playlist", "win.playlist-add-paths");
    let remove = ("Remove from Playlist", "win.playlist-remove-paths");
    if is_dir || targets > 1 {
        vec![add, remove]
    } else if crate::playlist::contains(path) {
        vec![remove]
    } else if path.file_name().is_some_and(|name| crate::fs::walk::is_media_name(&name.to_string_lossy())) {
        vec![add]
    } else {
        Vec::new()
    }
}

/// The pictures and videos among `targets`, and those in and under the ones that are folders. This reads the disk, so
/// it runs on a worker thread.
fn media_among(targets: &[Location], show_hidden: bool) -> Vec<Location> {
    let mut found = Vec::new();
    for target in targets {
        if vfs::blocking::stat(target).is_ok_and(|file| file.is_dir()) {
            found.extend(crate::fs::walk::media_files(target, show_hidden));
        } else if target.file_name().is_some_and(|name| crate::fs::walk::is_media_name(&name.to_string_lossy())) {
            found.push(target.clone());
        }
    }
    found
}

/// How a message names what a playlist change was to: the file if there was one, or how many.
fn count_text(paths: &[Location], count: usize) -> String {
    match paths {
        [path] if count == 1 => format!("“{}”", path.name()),
        _ if count == 1 => "1 item".to_owned(),
        _ => format!("{count} items"),
    }
}

/// Reads the playlist file at `path`. Entries that are not pictures or videos, by their names, count as skipped: audio
/// is common in these files and the viewer has nothing to show for it.
fn read_playlist_file(path: &Location) -> Result<format::Parsed, vfs::VfsError> {
    let bytes = vfs::blocking::read(path)?;
    Ok(playlist_from_bytes(&bytes, &path.parent().unwrap_or_else(|| path.clone())))
}

/// Shows the playlist window's header as `style` says: `full`, `compact` (shorter, with a smaller title), or `none`, which hides it.
fn apply_playlist_header_style(header: &adw::HeaderBar, style: &str) {
    header.set_visible(style != "none");
    header.set_show_title(style != "none");
    if style == "compact" {
        header.add_css_class("playlist-header-compact");
    } else {
        header.remove_css_class("playlist-header-compact");
    }
}

/// The pictures and videos a playlist's text lists, with how many entries it had that are not those left out. Relative
/// entries are found from `base`. The indices the file keeps for its orders, played items and item shown are moved with
/// the items that are kept.
fn playlist_from_bytes(bytes: &[u8], base: &Location) -> format::Parsed {
    let format::Parsed { paths, titles, durations, skipped, mut state } = format::read(bytes, base);
    let listed = paths.len();
    let mut kept_paths = Vec::with_capacity(listed);
    let mut kept_titles = Vec::with_capacity(listed);
    let mut kept_durations = Vec::with_capacity(listed);
    let mut positions = Vec::with_capacity(listed);
    for ((path, title), duration) in paths.into_iter().zip(titles).zip(durations) {
        if playlist::is_playable(&path) {
            positions.push(Some(kept_paths.len()));
            kept_paths.push(path);
            kept_titles.push(title);
            kept_durations.push(duration);
        } else {
            positions.push(None);
        }
    }
    // An order that no longer holds each kept item once and only once, such as one naming a skipped entry twice, is
    // dropped rather than becoming a different order.
    let len = kept_paths.len();
    let keep = |indices: Vec<usize>| {
        let mut seen = HashSet::new();
        let order: Vec<usize> =
            indices.into_iter().filter_map(|index| positions.get(index).copied().flatten()).filter(|index| seen.insert(*index)).collect();
        (order.len() == len).then_some(order)
    };
    state.shuffled = state.shuffled.and_then(&keep);
    state.made = state.made.and_then(&keep);
    state.played = state.played.into_iter().filter_map(|index| positions.get(index).copied().flatten()).collect();
    state.current = state.current.and_then(|index| positions.get(index).copied().flatten());
    format::Parsed { paths: kept_paths, titles: kept_titles, durations: kept_durations, skipped: skipped + listed - len, state }
}

/// The file types the playlist dialogs offer: all the formats, then each one.
fn playlist_file_filters() -> gio::ListStore {
    let filters = gio::ListStore::new::<gtk::FileFilter>();
    for (name, suffixes) in [
        ("All Playlists", &["m3u8", "m3u", "pls", "xspf"][..]),
        ("M3U Playlist", &["m3u8", "m3u"][..]),
        ("PLS Playlist", &["pls"][..]),
        ("XSPF Playlist", &["xspf"][..]),
    ] {
        let filter = gtk::FileFilter::new();
        filter.set_name(Some(name));
        for suffix in suffixes {
            filter.add_suffix(suffix);
        }
        filters.append(&filter);
    }
    filters
}

/// The folder a step moves to from `current`, in depth-first order of the folder tree: the next or previous folder,
/// or with `media` the next or previous one that holds media the filter accepts. This reads the disk, so it runs on a
/// worker thread.
fn walk_folder(current: &Location, filter: crate::fs::walk::MediaFilter, forward: bool, media: bool) -> Option<Location> {
    let children = |folder: &Location| crate::fs::walk::child_directories(folder, filter.show_hidden);
    let has_media = |folder: &Location| crate::fs::walk::has_media(folder, filter);
    match (forward, media) {
        (true, false) => crate::fs::walk::next_folder(current, &children),
        (false, false) => crate::fs::walk::previous_folder(current, &children),
        (true, true) => crate::fs::walk::next_media_folder(current, &children, &has_media),
        (false, true) => crate::fs::walk::previous_media_folder(current, &children, &has_media),
    }
}
