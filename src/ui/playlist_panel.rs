//! The playlist panel: the items in a table of columns, a search field, and a toolbar of buttons that act on the list. The
//! columns can be resized and hidden, and their contents are ellipsized to fit. A click on a sortable column's heading
//! sorts the playlist by it, and a right click on an item opens its menu. The panel is one widget, which sits beside the
//! browse view or, when detached, in a window of its own. What the panel asks for, it asks of the window through its
//! `win.playlist-*` actions.

use crate::settings::Settings;

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::UNIX_EPOCH;

use gtk::pango::EllipsizeMode;
use gtk::prelude::*;
use gtk::{gdk, gio, glib};

use super::drag;
use super::media_viewer::is_video;
use super::menus;
use super::playlist_toolbar::{Slot, Toolbar};
use crate::fs::metadata::{anonymous, MediaInfo};
use crate::playlist;
use crate::services::scripts;
use crate::storage::favourites::is_favourite;
use crate::vfs::{Location, FAVOURITES_SCHEME};

/// The columns in order: the setting that shows each, the window action that toggles it, the menu label of that action,
/// its title, and how wide it starts, in pixels. The position column is -1 wide, which is as wide as its marker, and cannot be resized.
pub const COLUMNS: [(&str, &str, &str, &str, i32); 4] = [
    ("playlist.columns.position", "playlist-show-position", "Show position column", "#", -1),
    ("playlist.columns.name", "playlist-show-name", "Show name column", "Name", -1),
    ("playlist.columns.length", "playlist-show-length", "Show length column", "Length", -1),
    ("playlist.columns.filename", "playlist-show-filename", "Show filename column", "Filename / URL", 300),
];

/// A column the playlist can be sorted by. The position is not one, as it is the order the list is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SortColumn {
    Name,
    Length,
    Filename,
}

impl SortColumn {
    /// The column the action that sorts by it names.
    pub fn name(self) -> &'static str {
        match self {
            Self::Name => "name",
            Self::Length => "length",
            Self::Filename => "filename",
        }
    }

    /// The column named `name` by the action that sorts by it.
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "name" => Some(Self::Name),
            "length" => Some(Self::Length),
            "filename" => Some(Self::Filename),
            _ => None,
        }
    }
}

/// What the list shows that a rebuild of its model would otherwise lose: the selected items, by path, and how far the
/// list is scrolled down.
#[derive(Default)]
struct ViewState {
    selected: HashSet<String>,
    scroll: f64,
}

pub struct PlaylistPanel {
    content: gtk::Box,
    view: gtk::ColumnView,
    /// The items' paths, in the order shown.
    paths: gtk::StringList,
    /// What `paths` holds, to compare with the playlist.
    shown: RefCell<Vec<String>>,
    /// The position of the item marked as the current one.
    current: Rc<Cell<Option<u32>>>,
    /// The path of that item, which the view scrolls to when it changes, but not when the item only changes place.
    current_path: RefCell<Option<String>>,
    /// The number cells showing an item now. Weak, so a cell GTK has let go of is not kept alive here.
    rows: Rc<RefCell<Vec<glib::WeakRef<gtk::ListItem>>>>,
    /// The length cells showing an item now, which are asked for again as the playlist scrolls. Weak, as `rows` is.
    lengths: Rc<RefCell<Vec<glib::WeakRef<gtk::Label>>>>,
    /// The heart images in the name cells showing an item now, shown again as a favourite changes. Weak, as `lengths` is.
    hearts: Rc<RefCell<Vec<glib::WeakRef<gtk::Image>>>>,
    /// The length column, sized to what its cells show. Shared with the cell factory, whose length labels ask for it to
    /// be sized again when a length is read or changes.
    length_column: Rc<RefCell<Option<gtk::ColumnViewColumn>>>,
    /// The filter that keeps the items the search field matches, and the model it filters.
    filter: gtk::CustomFilter,
    /// How the search filters by favourite, re-applied when a favourite changes.
    favourite_filter: Rc<Cell<FavouriteFilter>>,
    filtered: gtk::FilterListModel,
    /// Each item's path, with its title and file name in lower case, for the search to match against.
    searchable: Rc<RefCell<HashMap<String, String>>>,
    selection: gtk::MultiSelection,
    /// The actions on the selected item, which the toolbar's buttons run.
    actions: gio::SimpleActionGroup,
    search: gtk::SearchBar,
    entry: gtk::SearchEntry,
    /// The number of the latest request to put the scroll position back, so an older request stops when a newer one
    /// starts.
    scroll_revision: Rc<Cell<u64>>,
    /// The row a scroll to the current item is still waiting to bring into view, until the view has laid its rows out.
    scroll_target: Rc<Cell<Option<u32>>>,
}

impl PlaylistPanel {
    /// Makes the panel, showing the playlist as it is. The columns shown and the lengths read follow `settings`.
    pub fn new(settings: &Settings) -> Self {
        crate::debug_log!("playlist-debug: panel new");
        let current = Rc::new(Cell::new(None));
        let rows = Rc::new(RefCell::new(Vec::new()));
        let lengths = Rc::new(RefCell::new(Vec::new()));
        let hearts = Rc::new(RefCell::new(Vec::new()));
        let length_column: Rc<RefCell<Option<gtk::ColumnViewColumn>>> = Rc::new(RefCell::new(None));
        let paths = gtk::StringList::new(&[]);
        let query = Rc::new(RefCell::new(String::new()));
        let favourite_filter = Rc::new(Cell::new(FavouriteFilter::default()));
        let searchable: Rc<RefCell<HashMap<String, String>>> = Rc::new(RefCell::new(HashMap::new()));
        let filter = gtk::CustomFilter::new({
            let (query, searchable, favourite_filter) =
                (query.clone(), searchable.clone(), favourite_filter.clone());
            move |object| {
                let query = query.borrow();
                let wanted = favourite_filter.get();
                if query.is_empty() && wanted == FavouriteFilter::Any {
                    return true;
                }
                let Some(path) = object.downcast_ref::<gtk::StringObject>() else { return false };
                let stored = path.string();
                let text_matches = query.is_empty()
                    || searchable.borrow().get(stored.as_str()).is_some_and(|text| text.contains(query.as_str()));
                text_matches && wanted.matches(&Location::from_stored(stored.as_str()))
            }
        });
        let filtered = gtk::FilterListModel::new(Some(paths.clone()), Some(filter.clone()));
        let selection = gtk::MultiSelection::new(Some(filtered.clone()));
        let view = gtk::ColumnView::new(Some(selection.clone()));
        view.add_css_class("data-table");
        view.connect_activate(|view, position| {
            crate::debug_log!("playlist-debug: activate view row {position}");
            // The position is the row's in the view, which the search may have narrowed, so the item is found by its path.
            let path = view.model().and_then(|model| model.item(position)).and_downcast::<gtk::StringObject>();
            let Some(index) = path.and_then(|path| path_position(path.string().as_str())) else { return };
            let _ = view.activate_action("win.playlist-play-index", Some(&index.to_variant()));
        });

        // The sorter of each sortable column compares nothing, so the view keeps the order the playlist is in. Clicking
        // a heading tells the window to sort the playlist instead.
        let mut sortable = Vec::new();
        let saved_widths: Vec<i32> = settings.value("playlist.columns.widths").get().unwrap_or_default();
        for (index, (key, _, _, title, width)) in COLUMNS.into_iter().enumerate() {
            let factory = cell_factory(index, settings, &current, &rows, &lengths, &hearts, &length_column, &searchable, &filter);
            let column = gtk::ColumnViewColumn::new(Some(title), Some(factory));
            if index == 2 {
                *length_column.borrow_mut() = Some(column.clone());
            }
            column.set_resizable(width >= 0);
            // The name fills the room between the position and the length, which are sized to their contents.
            column.set_expand(index == 1);
            if width >= 0 {
                column.set_fixed_width(saved_widths.get(index).copied().filter(|saved| *saved > 0).unwrap_or(width));
            }
            settings.bind(key, &column, "visible").build();
            let sort = match index {
                1 => Some(SortColumn::Name),
                2 => Some(SortColumn::Length),
                3 => Some(SortColumn::Filename),
                _ => None,
            };
            if let Some(sort) = sort {
                column.set_sorter(Some(&gtk::CustomSorter::new(|_, _| gtk::Ordering::Equal)));
                sortable.push((sort, column.clone()));
            }
            column.connect_fixed_width_notify({
                let (view, settings) = (view.downgrade(), settings.clone());
                move |_| {
                    if let Some(view) = view.upgrade() {
                        save_column_widths(&view, &settings);
                    }
                }
            });
            view.append_column(&column);
        }
        // The sort the playlist was left in shows in its column's heading. The playlist is already in that order, so
        // nothing is sorted again.
        let (sort_name, descending): (String, bool) = settings.value("playlist.sort").get().unwrap_or_default();
        if let Some((_, column)) = sortable.iter().find(|(sort, _)| sort.name() == sort_name) {
            let order = if descending { gtk::SortType::Descending } else { gtk::SortType::Ascending };
            view.sort_by_column(Some(column), order);
        }
        if let Some(sorter) = view.sorter() {
            let view_weak = view.downgrade();
            let sortable: Vec<(SortColumn, glib::WeakRef<gtk::ColumnViewColumn>)> =
                sortable.iter().map(|(sort, column)| (*sort, column.downgrade())).collect();
            sorter.connect_changed(move |sorter, _| {
                let Some(sorter) = sorter.downcast_ref::<gtk::ColumnViewSorter>() else { return };
                let Some(column) = sorter.primary_sort_column() else { return };
                let Some((sort, _)) =
                    sortable.iter().find(|(_, candidate)| candidate.upgrade().is_some_and(|candidate| candidate == column))
                else { return };
                let descending = sorter.primary_sort_order() == gtk::SortType::Descending;
                if let Some(view) = view_weak.upgrade() {
                    let _ = view.activate_action("win.playlist-sort", Some(&(sort.name(), descending).to_variant()));
                }
            });
        }

        let scroller = gtk::ScrolledWindow::new();
        scroller.set_hscrollbar_policy(gtk::PolicyType::Automatic);
        scroller.set_vscrollbar_policy(gtk::PolicyType::Automatic);
        scroller.set_vexpand(true);
        scroller.set_child(Some(&view));
        scroller.vadjustment().connect_value_changed({
            let (lengths, settings) = (lengths.clone(), settings.clone());
            move |adjustment| {
                crate::debug_log!("playlist-debug: scroll value={}", adjustment.value());
                bring_visible_lengths_forward(&lengths, settings.boolean("playlist.fetch-in-background"));
            }
        });

        let search = gtk::SearchBar::new();
        search.set_show_close_button(true);
        let entry = gtk::SearchEntry::new();
        entry.set_placeholder_text(Some("Filter the playlist"));
        entry.set_hexpand(true);
        // The favourite filter is a button at the start of the search bar's centre box, opposite its close button at
        // the end, with the entry as the centre widget between them. The button never takes the focus the entry's
        // text should keep.
        let favourites = gtk::ToggleButton::new();
        favourites.add_css_class("flat");
        favourites.set_focus_on_click(false);
        show_favourite_filter(&favourites, FavouriteFilter::Any);
        match centre_box(search.upcast_ref()) {
            Some(centre) => {
                search.set_child(Some(&entry));
                centre.set_start_widget(Some(&favourites));
            }
            None => {
                // No centre box to put the button in: fall back to a row of the button and the entry.
                let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
                row.append(&favourites);
                row.append(&entry);
                search.set_child(Some(&row));
            }
        }
        search.connect_entry(&entry);
        favourites.connect_clicked({
            let (favourite_filter, filter) = (favourite_filter.clone(), filter.clone());
            move |button| {
                let next = favourite_filter.get().next();
                favourite_filter.set(next);
                show_favourite_filter(button, next);
                filter.changed(gtk::FilterChange::Different);
            }
        });
        entry.connect_search_changed({
            let (query, filter) = (query.clone(), filter.clone());
            move |entry| {
                *query.borrow_mut() = entry.text().to_lowercase();
                filter.changed(gtk::FilterChange::Different);
            }
        });
        // Closing the search shows every item again.
        search.connect_search_mode_enabled_notify({
            let (entry, favourites, favourite_filter) =
                (entry.clone(), favourites.clone(), favourite_filter.clone());
            move |search| {
                if !search.is_search_mode() {
                    entry.set_text("");
                    favourite_filter.set(FavouriteFilter::Any);
                    show_favourite_filter(&favourites, FavouriteFilter::Any);
                }
            }
        });

        let actions = selection_actions(&selection, &view);
        let toolbar = toolbar(&actions, &search);

        let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
    content.add_css_class("playlist-panel");
        content.append(&scroller);
        content.append(&search);
        content.append(toolbar.widget());
        content.set_vexpand(true);

        let drop = gtk::DropTarget::new(gdk::FileList::static_type(), gdk::DragAction::COPY);
        drop.connect_drop(|target, value, _, _| {
            let dropped: Vec<String> = drag::dropped_paths(value).iter().map(|path| path.to_stored()).collect();
            let Some(widget) = target.widget() else { return false };
            !dropped.is_empty() && widget.activate_action("win.playlist-add-paths", Some(&dropped.to_variant())).is_ok()
        });
        content.add_controller(drop);

        let panel = Self {
            content,
            view,
            paths,
            shown: RefCell::new(Vec::new()),
            current,
            current_path: RefCell::new(None),
            rows,
            lengths,
            hearts,
            favourite_filter,
            length_column,
            filter,
            filtered,
            searchable,
            selection,
            actions,
            search,
            entry,
            scroll_revision: Rc::new(Cell::new(0)),
            scroll_target: Rc::new(Cell::new(None)),
        };
        panel.refresh();
        panel
    }

    /// The panel's widget, which the window puts beside the browse view or in a window of its own.
    pub fn content(&self) -> &gtk::Box {
        &self.content
    }

    /// Shows the playlist's items as they are now, in the order they are shown, with their titles and lengths. Only the
    /// items that changed are added and removed, so the list keeps its place. Every row is bound again, as titles and
    /// lengths may have changed. The selected items stay selected at their new places.
    pub fn refresh(&self) {
        crate::debug_log!("playlist-debug: refresh start shown={}", self.shown.borrow().len());
        let state = self.view_state();
        let (items, searchable) = playlist::with(|list| {
            let items: Vec<String> = list.order().iter().map(|path| path.to_stored()).collect();
            let searchable: HashMap<String, String> = list
                .order()
                .iter()
                .map(|path| {
                    let name = path.file_name().map_or_else(String::new, |name| name.to_string_lossy().into_owned());
                    let remote = crate::fs::remote_title(path).flatten().unwrap_or_default();
                    (path.to_stored(), format!("{} {remote} {name}", list.title(path)).to_lowercase())
                })
                .collect();
            (items, searchable)
        });
        *self.searchable.borrow_mut() = searchable;
        self.filter.changed(gtk::FilterChange::Different);
        let mut shown = self.shown.borrow_mut();
        let start = items.iter().zip(shown.iter()).take_while(|(item, row)| item == row).count();
        let most = items.len().min(shown.len()) - start;
        let end = items.iter().rev().zip(shown.iter().rev()).take(most).take_while(|(item, row)| item == row).count();
        let added: Vec<&str> = items[start..items.len() - end].iter().map(String::as_str).collect();
        crate::debug_log!("playlist-debug: refresh shown={} items={} start={start} end={end} removed={} added={}", shown.len(), items.len(), shown.len() - start - end, added.len());
        self.paths.splice(start as u32, (shown.len() - start - end) as u32, &added);
        self.paths.items_changed(0, items.len() as u32, items.len() as u32);

        *shown = items;
        crate::debug_log!("playlist-debug: refresh done items={} rows={} lengths={}", self.paths.n_items(), self.rows.borrow().len(), self.lengths.borrow().len());
        drop(shown);
        // The items may have changed which lengths are shown, so the length column is sized to them again.
        autosize_length_column(&self.length_column);
        // A change to the model drops the selection and the place the list was scrolled to, so they are put back as
        // they were. The items are selected by their paths, wherever they moved to, so they stay selected when the list
        // is rearranged, whether from a key, a button or a drop.
        self.restore_selection(&state);
        // The current item takes the list to its row, so the scroll is only put back when it does not move.
        if !self.refresh_current() {
            self.restore_scroll(&state);
        }
    }

    /// The list's selection and scroll position, which `refresh` keeps across the rebuild of its model.
    fn view_state(&self) -> ViewState {
        let scroll = self.view.vadjustment().map_or(0.0, |adjustment| adjustment.value());
        ViewState { selected: selected_paths(&self.selection), scroll }
    }

    /// Selects the rows showing the items in `state` again, as a rebuild makes new row objects.
    fn restore_selection(&self, state: &ViewState) {
        reselect(&self.selection, &state.selected);
    }

    /// Scrolls the list back to `state`'s place. The view can go back to the top once it lays its rows out again after a
    /// rebuild, so the place is put back over the next few frames, as far as the list's length allows.
    fn restore_scroll(&self, state: &ViewState) {
        const FRAMES: u32 = 8;
        let target = state.scroll;
        let frames = Cell::new(0u32);
        let revision = self.scroll_revision.clone();
        let this = revision.get() + 1;
        revision.set(this);
        self.scroll_target.set(None);
        let view = self.view.downgrade();
        self.view.add_tick_callback(move |_, _| {
            if revision.get() != this {
                return glib::ControlFlow::Break;
            }
            frames.set(frames.get() + 1);
            let Some(view) = view.upgrade() else { return glib::ControlFlow::Break };
            if let Some(adjustment) = view.vadjustment() {
                let bottom = (adjustment.upper() - adjustment.page_size()).max(adjustment.lower());
                adjustment.set_value(target.clamp(adjustment.lower(), bottom));
            }
            if frames.get() < FRAMES { glib::ControlFlow::Continue } else { glib::ControlFlow::Break }
        });
    }

    /// Shows the hearts in the name column again, as a favourite may have been made or taken back.
    pub fn refresh_favourites(&self) {
        self.hearts.borrow_mut().retain(|heart| {
            let Some(heart) = heart.upgrade() else { return false };
            heart.set_visible(has_heart(&Location::from_stored(heart.widget_name().as_str())));
            true
        });
        // A favourite made or taken back joins or leaves what a favourite filter shows.
        if self.favourite_filter.get() != FavouriteFilter::Any {
            self.filter.changed(gtk::FilterChange::Different);
        }
    }

    /// Whether the keyboard focus is in the panel.
    pub fn has_focus(&self) -> bool {
        self.content.root().and_downcast::<gtk::Window>().and_then(|window| gtk::prelude::GtkWindowExt::focus(&window)).is_some_and(|focus| {
            focus == *self.content.upcast_ref::<gtk::Widget>() || focus.is_ancestor(&self.content)
        })
    }

    /// Moves the keyboard focus to the list. Returns whether it took it.
    pub fn focus_list(&self) -> bool {
        self.view.grab_focus()
    }

    /// Selects only the row `step` rows from the selected ones, stopping at the ends: above them going up, below them
    /// going down. With none selected, a step forward selects the first row and a step back the last.
    pub fn select_step(&self, step: i32) {
        let rows = self.filtered.n_items();
        if rows == 0 {
            return;
        }
        let selected = selected_rows(&self.selection);
        let edge = if step < 0 { selected.first() } else { selected.last() };
        let row = match edge {
            None if step < 0 => rows - 1,
            None => 0,
            Some(edge) => edge.saturating_add_signed(step).min(rows - 1),
        };
        self.selection.select_item(row, true);
        reveal_rows(&self.view, &[row]);
    }

    /// Adds the rows from the selected ones to `step` rows beyond them, above them going up, below them going down, to
    /// the selection. A step past either end stops there.
    pub fn extend_selection(&self, step: i32) {
        let rows = self.filtered.n_items();
        let selected = selected_rows(&self.selection);
        let Some(&edge) = (if step < 0 { selected.first() } else { selected.last() }) else { return self.select_step(step) };
        if rows == 0 {
            return;
        }
        let row = edge.saturating_add_signed(step).min(rows - 1);
        let (start, end) = if row < edge { (row, edge) } else { (edge, row) };
        if start != end {
            self.selection.select_range(start, end - start + 1, false);
            reveal_rows(&self.view, &[row]);
        }
    }

    /// Selects every row the view shows.
    pub fn select_all(&self) {
        self.selection.select_all();
    }

    /// Runs one of the actions on the selected items, such as `move-up`, if it is enabled.
    pub fn run_selection_action(&self, name: &str) {
        gio::prelude::ActionGroupExt::activate_action(&self.actions, name, None);
    }

    /// Shows the search field and moves the focus into it, or hides it and gives the focus back to the list.
    pub fn toggle_search(&self) {
        if self.search.is_search_mode() {
            self.search.set_search_mode(false);
            self.view.grab_focus();
        } else {
            self.focus_search();
        }
    }

    /// Shows the search field, if it is hidden, and moves the focus into it.
    pub fn focus_search(&self) {
        self.search.set_search_mode(true);
        self.entry.grab_focus();
    }

    /// Marks the playlist's current item, and brings it into view. Returns whether it scrolled the list to it.
    pub fn refresh_current(&self) -> bool {
        let current = playlist::with(|list| list.current()).map(|index| index as u32);
        self.current.set(current);
        let path = current.and_then(|current| playlist::with(|list| list.order().get(current as usize).map(|path| path.to_stored())));
        let moved = self.current_path.replace(path.clone()) != path;
        crate::debug_log!("playlist-debug: refresh_current current={current:?} moved={moved} rows={}", self.rows.borrow().len());
        for item in self.rows.borrow().iter().filter_map(|row| row.upgrade()) {
            let Some(position) = playlist_position(&item) else { continue };
            let shown = current == Some(position);
            mark_current_row(&item, shown);
            if let Some(number) = item.child().and_downcast::<gtk::Label>() {
                set_label_if_changed(&number, &number_text(position));
            }
        }
        // A rebuild of the model while the scroll waits for the view to lay out must scroll again, as it undoes the scroll.
        let Some(row) = current.filter(|_| moved || self.scroll_target.get().is_some()).and_then(|current| self.view_position(current)) else {
            return false;
        };
        self.scroll_to_row(row);
        true
    }

    /// Scrolls the list to bring `row` into view. The view lays its rows out over the frames after its model or the
    /// current item changes, and a scroll asked for before that lands on rows that are not there yet, so it is asked
    /// for again over the next few frames. A newer scroll of either kind replaces an older one.
    fn scroll_to_row(&self, row: u32) {
        const FRAMES: u32 = 4;
        let revision = self.scroll_revision.clone();
        let this = revision.get() + 1;
        revision.set(this);
        self.scroll_target.set(Some(row));
        let target = self.scroll_target.clone();
        let frames = Cell::new(0u32);
        // Which edge the row is brought to is decided once, as the view's idea of where the row is changes while it
        // lays out, and a scroll that went one way must not be undone by one the other way.
        let edge: Cell<Option<Edge>> = Cell::new(None);
        let view = self.view.downgrade();
        self.view.add_tick_callback(move |_, _| {
            if revision.get() != this {
                return glib::ControlFlow::Break;
            }
            frames.set(frames.get() + 1);
            if let Some(view) = view.upgrade() {
                edge.set(reveal_row(&view, row, edge.get()));
            }
            if frames.get() < FRAMES {
                return glib::ControlFlow::Continue;
            }
            target.set(None);
            glib::ControlFlow::Break
        });
    }

    /// Where the item at playlist position `index` is in the view, or nothing if the search leaves it out.
    fn view_position(&self, index: u32) -> Option<u32> {
        let path = playlist::with(|list| list.order().get(index as usize).map(|path| path.to_stored()))?;
        (0..self.filtered.n_items()).find(|row| {
            self.filtered.item(*row).and_downcast::<gtk::StringObject>().is_some_and(|item| item.string().as_str() == path)
        })
    }

    /// The number of rows the panel has.
    #[cfg(test)]
    pub fn row_count(&self) -> u32 {
        self.paths.n_items()
    }

    /// Whether the column at `index`, in the order of `COLUMNS`, is shown.
    #[cfg(test)]
    pub fn column_shown(&self, index: u32) -> bool {
        self.view.columns().item(index).and_downcast::<gtk::ColumnViewColumn>().is_some_and(|column| column.is_visible())
    }
}

/// The edge of the visible rows that a row is brought to.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Edge {
    Top,
    Bottom,
}

/// Scrolls `view` just far enough to show `row`: to the row at the top edge if it is above the visible rows, to the row at
/// the bottom edge if it is below them, and not at all if it is already shown. The rows are taken to be of equal height.
/// With `edge`, the edge an earlier call chose, it only scrolls that way. Returns the edge the row is being brought to.
fn reveal_row(view: &gtk::ColumnView, row: u32, edge: Option<Edge>) -> Option<Edge> {
    let adjustment = view.vadjustment()?;
    let count = view.model().map_or(0, |model| model.n_items());
    if count == 0 {
        return edge;
    }
    let height = (adjustment.upper() - adjustment.lower()) / f64::from(count);
    let top = adjustment.lower() + height * f64::from(row);
    let bottom = top + height;
    let (value, page) = (adjustment.value(), adjustment.page_size());
    let edge = edge.or(if top < value {
        Some(Edge::Top)
    } else if bottom > value + page {
        Some(Edge::Bottom)
    } else {
        None
    });
    match edge {
        Some(Edge::Top) if top < value => adjustment.set_value(top),
        Some(Edge::Bottom) if bottom > value + page => adjustment.set_value(bottom - page),
        _ => {}
    }
    edge
}

/// Gives the row that `list_item` is in the `current-item` class while `current` is set, so the current item can be styled.
/// A row not in the view yet is left alone, as GTK's only reference to it is still floating: a wrapper around it would take
/// that reference and free the row when dropped. Such a row is marked when it is mapped.
fn mark_current_row(list_item: &gtk::ListItem, current: bool) {
    let Some(child) = list_item.child().filter(|child| child.root().is_some()) else { return };
    let Some(mut row) = child.parent() else { return };
    while row.css_name().as_str() != "row" {
        let Some(parent) = row.parent() else { return };
        row = parent;
    }
    if current {
        row.add_css_class("current-item");
    } else {
        row.remove_css_class("current-item");
    }
}

/// How the search filters the playlist by favourite: not at all, only favourites, or everything but favourites.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum FavouriteFilter {
    #[default]
    Any,
    Favourites,
    NotFavourites,
}

/// The centre box inside a search bar, which holds its entry as the centre widget and its close button at the end,
/// if the search bar has one laid out yet.
fn centre_box(widget: &gtk::Widget) -> Option<gtk::CenterBox> {
    let mut child = widget.first_child();
    while let Some(child_widget) = child {
        if let Some(centre) = child_widget.downcast_ref::<gtk::CenterBox>() {
            return Some(centre.clone());
        }
        if let Some(centre) = centre_box(&child_widget) {
            return Some(centre);
        }
        child = child_widget.next_sibling();
    }
    None
}

/// Shows `filter` on the favourite filter's button in the search row: a greyed-out heart while it filters nothing, a red heart
/// toggled for `Favourites`, and a broken heart toggled for `NotFavourites`. The tooltip names what is shown and
/// what the next click shows.
fn show_favourite_filter(button: &gtk::ToggleButton, filter: FavouriteFilter) {
    button.set_tooltip_text(Some(filter.tooltip()));
    button.set_active(filter != FavouriteFilter::Any);
    button.set_icon_name(match filter {
        FavouriteFilter::NotFavourites => "rsimgv-heart-broken-symbolic",
        _ => "emblem-favorite-symbolic",
    });
    button.remove_css_class("favourite-button");
    button.remove_css_class("favourite-filter-off");
    match filter {
        FavouriteFilter::Any => button.add_css_class("favourite-filter-off"),
        FavouriteFilter::Favourites => button.add_css_class("favourite-button"),
        FavouriteFilter::NotFavourites => {}
    }
}

impl FavouriteFilter {
    /// The filter the next click of the favourite filter's button asks for, cycling through all three.
    fn next(self) -> Self {
        match self {
            Self::Any => Self::Favourites,
            Self::Favourites => Self::NotFavourites,
            Self::NotFavourites => Self::Any,
        }
    }

    /// What `self` shows, and what clicking the favourite filter's button shows next.
    fn tooltip(self) -> &'static str {
        match self {
            Self::Any => "Showing every item. Click to show only favourites.",
            Self::Favourites => "Showing only favourites. Click to hide favourites.",
            Self::NotFavourites => "Hiding favourites. Click to show every item.",
        }
    }

    /// Whether the item at `path` is shown under this filter.
    fn matches(self, path: &Location) -> bool {
        match self {
            Self::Any => true,
            Self::Favourites => has_heart(path),
            Self::NotFavourites => !has_heart(path),
        }
    }
}

/// Whether `path` carries the heart at the right of its name: a favourite, where everything in the favourites
/// folder is one.
fn has_heart(path: &Location) -> bool {
    path.scheme() == FAVOURITES_SCHEME || is_favourite(path)
}

/// The name label in a name cell, whose child is a box holding the label and the heart after it.
fn name_label(cell: &gtk::Widget) -> Option<gtk::Label> {
    cell.first_child().and_downcast::<gtk::Label>()
}

/// The heart image in a name cell.
fn name_heart(cell: &gtk::Widget) -> Option<gtk::Image> {
    cell.last_child().and_downcast::<gtk::Image>()
}

/// The number cell's text: the item's place, or the marker for the one shown.
fn number_text(position: u32) -> String {
    (position + 1).to_string()
}

/// The length a time of `duration` seconds is shown as, `MM:SS` under an hour and `HH:MM:SS` from an hour on,
/// or `--:--` if it is not known.
fn length_text(duration: Option<f64>) -> String {
    let Some(seconds) = duration.filter(|seconds| seconds.is_finite() && *seconds >= 0.0) else { return "--:--".to_owned() };
    let total = seconds.round() as u64;
    let (hours, minutes, seconds) = (total / 3600, total % 3600 / 60, total % 60);
    if hours > 0 {
        format!("{hours:02}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes:02}:{seconds:02}")
    }
}

/// How wide `text` is in pixels, measured with a label of its own.
fn text_width(text: &str) -> i32 {
    gtk::Label::new(Some(text)).measure(gtk::Orientation::Horizontal, -1).1
}

/// Sizes the length column to its contents: as wide as the widest length the playlist shows — `MM:SS`, or `HH:MM:SS`
/// where an item is an hour or more — and at least as wide as its heading. The cells' margins and padding, and the
/// heading's own padding and sort marker, are allowed for.
fn autosize_length_column(length_column: &Rc<RefCell<Option<gtk::ColumnViewColumn>>>) {
    let Some(column) = length_column.borrow().clone() else { return };
    let (mut short, mut long) = (false, false);
    playlist::with(|list| {
        for path in list.order() {
            if !is_video(path) {
                continue;
            }
            match list.duration(path).filter(|seconds| seconds.is_finite() && *seconds >= 0.0) {
                Some(seconds) if seconds.round() >= 3600.0 => long = true,
                _ => short = true,
            }
            if short && long {
                break;
            }
        }
    });
    let mut width = text_width("Length") + 24;
    if short {
        width = width.max(text_width("00:00"));
    }
    if long {
        width = width.max(text_width("00:00:00"));
    }
    // The length label's margins and the cell's padding.
    width += 10;
    if column.fixed_width() != width {
        column.set_fixed_width(width);
    }
}

/// The modification time and size of the file at `path`, which its metadata is kept against.
/// A file that is not local is not asked about, since that could stall the interface: what its folder's listing said is
/// used, if the folder is listed.
pub fn stamp(location: &Location) -> Option<(i64, u64)> {
    let Some(path) = location.as_local_path() else {
        let entry = crate::fs::FileStore::shared().peek(location)?;
        return Some((entry.modified() as i64, entry.size().max(0) as u64));
    };
    let metadata = std::fs::metadata(path).ok()?;
    let mtime = metadata.modified().ok()?.duration_since(UNIX_EPOCH).ok()?.as_secs() as i64;
    Some((mtime, metadata.len()))
}

/// Sets a label's text only when it differs, so a cell bound again to the same item does not update its text.
fn set_label_if_changed(label: &gtk::Label, text: &str) {
    if label.label().as_str() != text {
        label.set_label(text);
    }
}

/// Shows the length of the item at `path` in `label`. Its metadata is used if it is known. Otherwise, if `fetch`, it is
/// read in the background and shown once it is; if not, it is read when the item is played. The label remembers the
/// path it shows, so a reading that arrives after the row shows another item is dropped.
fn show_length(label: &gtk::Label, path: &Location, fetch: bool) {
    crate::debug_log!("playlist-debug: show_length path={} fetch={fetch}", anonymous(path));
    label.set_widget_name(&path.to_stored());
    set_label_if_changed(&label, "");
    // Only videos have a length, so a picture shows none.
    if !is_video(path) {
        return;
    }
    // A length saved with the playlist shows until the file's own metadata is read.
    let saved = crate::playlist::with(|list| list.duration(path));
    set_label_if_changed(&label, &length_text(saved));
    let Some((mtime, size)) = stamp(path) else { return };
    let info = MediaInfo::shared();
    if !fetch {
        let duration = info.get(path, mtime, size).and_then(|metadata| metadata.duration);
        remember_duration(path, duration);
        set_label_if_changed(&label, &length_text(duration.or(saved)));
        return;
    }
    let shows = Rc::new({
        let weak = label.downgrade();
        let name = path.to_stored();
        move || weak.upgrade().is_some_and(|label| label.widget_name().as_str() == name)
    });
    // Only a length on screen is still wanted, so one scrolled away is dropped from the queue until it is back.
    let wanted = {
        let (shows, weak) = (shows.clone(), label.downgrade());
        move || shows() && weak.upgrade().is_some_and(|label| on_screen(&label))
    };
    let ready = {
        let shows = shows.clone();
        let weak = label.downgrade();
        let info = info.clone();
        let path = path.clone();
        move || {
            if let (true, Some(label)) = (shows(), weak.upgrade()) {
                let duration = info.get(&path, mtime, size).and_then(|metadata| metadata.duration);
                remember_duration(&path, duration);
                set_label_if_changed(&label, &length_text(duration.or(saved)));
            }
        }
    };
    let metadata = info.request(path, mtime, size, wanted, ready);
    let duration = metadata.and_then(|metadata| metadata.duration);
    remember_duration(path, duration);
    set_label_if_changed(&label, &length_text(duration.or(saved)));
}

/// Keeps a length read for a playlist item, so it is saved with the playlist.
fn remember_duration(path: &Location, duration: Option<f64>) {
    if let Some(seconds) = duration {
        crate::playlist::with(|list| list.set_duration(path, seconds));
    }
}

/// Whether `label` is at least partly on screen in the playlist. A label not laid out yet counts as on screen, as it is
/// about to be.
fn on_screen(label: &gtk::Label) -> bool {
    let Some(scroller) = label.ancestor(gtk::ScrolledWindow::static_type()) else { return true };
    let Some(bounds) = label.compute_bounds(&scroller) else { return true };
    bounds.y() < scroller.height() as f32 && bounds.y() + bounds.height() > 0.0
}

/// Brings the lengths on screen forward as the playlist scrolls. One still queued moves to the front of the queue, and
/// one dropped while it was off screen is asked for again.
fn bring_visible_lengths_forward(lengths: &RefCell<Vec<glib::WeakRef<gtk::Label>>>, fetch: bool) {
    let visible: Vec<gtk::Label> = lengths.borrow().iter().filter_map(|label| label.upgrade()).filter(|label| on_screen(label)).collect();
    crate::debug_log!("playlist-debug: visible lengths={} of {}", visible.len(), lengths.borrow().len());
    let info = MediaInfo::shared();
    for label in visible {
        let path = Location::from_stored(label.widget_name().as_str());
        match stamp(&path) {
            Some((mtime, size)) if info.is_pending(&path, mtime, size) => info.prioritise(&path, mtime, size),
            _ => show_length(&label, &path, fetch),
        }
    }
}

/// The factory of one column's cells. Each cell is a label, which can be dragged to move its item, takes items dropped on
/// it, and opens the item's menu on a right click. The name column's label sits in a box with a heart at its right end,
/// shown for a favourite. The number column also keeps the rows it binds, to mark the current one, and the name column
/// keeps the hearts it binds, to show a favourite made or taken back.
fn cell_factory(
    index: usize,
    settings: &Settings,
    current: &Rc<Cell<Option<u32>>>,
    rows: &Rc<RefCell<Vec<glib::WeakRef<gtk::ListItem>>>>,
    lengths: &Rc<RefCell<Vec<glib::WeakRef<gtk::Label>>>>,
    hearts: &Rc<RefCell<Vec<glib::WeakRef<gtk::Image>>>>,
    length_column: &Rc<RefCell<Option<gtk::ColumnViewColumn>>>,
    searchable: &Rc<RefCell<HashMap<String, String>>>,
    filter: &gtk::CustomFilter,
) -> gtk::SignalListItemFactory {
    let factory = gtk::SignalListItemFactory::new();
    let setup_settings = settings.clone();
    let setup_length_column = length_column.clone();
    let mapped_current = current.clone();
    factory.connect_setup(move |_, item| {
        let Some(item) = item.downcast_ref::<gtk::ListItem>() else { return };
        crate::debug_log!("playlist-debug: setup column={index}");
        let label = gtk::Label::new(None);
        // The name column's label has no margins of its own: the box holding it and the heart carries them.
        label.set_margin_start(if index == 1 { 0 } else { 3 });
        label.set_margin_end(if index == 1 { 0 } else { 3 });
        label.set_xalign(match index {
            0 | 2 => 1.0,
            _ => 0.0,
        });
        label.set_ellipsize(match index {
            0 => EllipsizeMode::None,
            3 => EllipsizeMode::Middle,
            _ => EllipsizeMode::End,
        });
        label.set_hexpand(index != 0);
        if index == 2 {
            // A length being read or changing may make the column's contents wider or narrower.
            let length_column = setup_length_column.clone();
            label.connect_notify_local(Some("label"), move |_, _| autosize_length_column(&length_column));
        }
        if index == 0 {
            let (weak, current) = (item.downgrade(), mapped_current.clone());
            label.connect_map(move |_| {
                let Some(item) = weak.upgrade() else { return };
                if let Some(position) = playlist_position(&item) {
                    mark_current_row(&item, current.get() == Some(position));
                }
            });
        }
        if index == 1 {
            // The name expands to fill the column, and the heart sits at the column's right end, after it.
            let cell = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            cell.set_margin_start(3);
            cell.set_margin_end(3);
            cell.set_hexpand(true);
            let heart = gtk::Image::from_icon_name("emblem-favorite-symbolic");
            heart.set_pixel_size(16);
            heart.set_halign(gtk::Align::End);
            heart.set_valign(gtk::Align::Center);
            heart.set_visible(false);
            heart.set_can_target(false);
            heart.add_css_class("playlist-favourite");
            cell.append(&label);
            cell.append(&heart);
            attach_row_controls(cell.upcast_ref(), item);
            item.set_child(Some(&cell));
        } else {
            attach_row_controls(label.upcast_ref(), item);
            item.set_child(Some(&label));
        }
        // The menu listens on the whole row, so a click anywhere on it, padding included, opens it.
        let (weak, menu_settings) = (item.downgrade(), setup_settings.clone());
        label.connect_realize(move |label| {
            let Some(item) = weak.upgrade() else { return };
            // The row spans every column, so only its first cell attaches the menu.
            if index != 0 {
                return;
            }
            let row = std::iter::successors(label.parent(), |widget| widget.parent()).find(|widget| widget.css_name() == "row");
            if let Some(row) = row {
                attach_row_menu(&row, &item, &menu_settings);
            }
        });
    });

    let current = current.clone();
    let bound_rows = rows.clone();
    let unbound_rows = rows.clone();
    let bound_lengths = lengths.clone();
    let unbound_lengths = lengths.clone();
    let bound_hearts = hearts.clone();
    let unbound_hearts = hearts.clone();
    let bind_settings = settings.clone();
    let bind_searchable = searchable.clone();
    let bind_filter = filter.clone();
    factory.connect_bind(move |_, item| {
        let Some(item) = item.downcast_ref::<gtk::ListItem>() else { return };
        let Some(cell) = item.child() else { return };
        // The name column's child is the box holding its label, where every other column's is the label itself.
        let label = if index == 1 { name_label(&cell) } else { cell.clone().downcast::<gtk::Label>().ok() };
        let (Some(label), Some(string)) = (label, item.item().and_downcast::<gtk::StringObject>()) else {
            return;
        };
        let text = string.string();
        crate::debug_log!("playlist-debug: bind column={index} item={}", anonymous(&Location::from_stored(text.as_str())));
        let path = &Location::from_stored(text.as_str());
        if index == 0 {
            let mut bound = bound_rows.borrow_mut();
            bound.retain(|row| row.upgrade().is_some());
            if !bound.iter().any(|row| row.upgrade().as_ref() == Some(item)) {
                bound.push(item.downgrade());
            }
        }
        match index {
            0 => {
                if let Some(position) = playlist_position(item) {
                    set_label_if_changed(&label, &number_text(position));
                    mark_current_row(item, current.get() == Some(position));
                }
            }
            1 => {
                label.set_widget_name(&path.to_stored());
                // The title given in the playlist itself stands where there is one; otherwise a remote title
                // where remote titles are shown, looked up for this row where it is not known yet.
                let custom = playlist::with(|list| list.custom_title(path));
                let known = crate::fs::remote_title(path);
                let shown = custom.clone().or_else(|| {
                    bind_settings
                        .boolean("browse.remote-titles")
                        .then(|| known.clone().flatten())
                        .flatten()
                });
                set_label_if_changed(
                    &label,
                    &shown.clone().unwrap_or_else(|| playlist::with(|list| list.title(path))),
                );
                if bind_settings.boolean("browse.remote-titles") && custom.is_none() && known.is_none() {
                    let (weak, stored) = (label.downgrade(), path.to_stored());
                    let (searchable, filter) = (bind_searchable.clone(), bind_filter.clone());
                    crate::vfs::request_remote_title(path, move |title| {
                        let Some(title) = title else { return };
                        {
                            let mut searchable = searchable.borrow_mut();
                            if let Some(text) = searchable.get_mut(&stored) {
                                if !text.contains(&title.to_lowercase()) {
                                    text.push(' ');
                                    text.push_str(&title.to_lowercase());
                                }
                            }
                        }
                        filter.changed(gtk::FilterChange::Different);
                        if let Some(label) = weak.upgrade() {
                            if label.widget_name().as_str() == stored {
                                set_label_if_changed(&label, &title);
                            }
                        }
                    });
                }
                label.set_tooltip_text(Some(&path.to_stored()));
                cell.set_tooltip_text(Some(&path.to_stored()));
                // An item played from the playlist is marked as such, so the list shows where it has been.
                if playlist::with(|list| list.is_played(path)) {
                    label.add_css_class("played-item");
                } else {
                    label.remove_css_class("played-item");
                }
                if let Some(heart) = name_heart(&cell) {
                    let mut bound = bound_hearts.borrow_mut();
                    bound.retain(|bound| bound.upgrade().is_some());
                    if !bound.iter().any(|bound| bound.upgrade().as_ref() == Some(&heart)) {
                        bound.push(heart.downgrade());
                    }
                    drop(bound);
                    heart.set_widget_name(&path.to_stored());
                    heart.set_visible(has_heart(path));
                }
            }
            2 => {
                let mut bound = bound_lengths.borrow_mut();
                bound.retain(|bound| bound.upgrade().is_some());
                if !bound.iter().any(|bound| bound.upgrade().as_ref() == Some(&label)) {
                    bound.push(label.downgrade());
                }
                drop(bound);
                show_length(&label, path, bind_settings.boolean("playlist.fetch-in-background"));
            }
            _ => set_label_if_changed(&label, &path.to_stored()),
        }
    });
    factory.connect_unbind(move |_, item| {
        let Some(item) = item.downcast_ref::<gtk::ListItem>() else { return };
        crate::debug_log!("playlist-debug: unbind column={index}");
        match index {
            0 => unbound_rows.borrow_mut().retain(|row| row.upgrade().is_some_and(|row| row != *item)),
            2 => {
                if let Some(label) = item.child().and_downcast::<gtk::Label>() {
                    unbound_lengths.borrow_mut().retain(|bound| bound.upgrade().is_some_and(|bound| bound != label));
                }
            }
            1 => {
                if let Some(cell) = item.child() {
                    if let Some(heart) = name_heart(&cell) {
                        unbound_hearts.borrow_mut().retain(|bound| bound.upgrade().is_some_and(|bound| bound != heart));
                    }
                }
            }
            _ => {}
        }
    });
    factory
}

/// Gives a cell the drag and drop behaviour of its item.
fn attach_row_controls(cell: &gtk::Widget, item: &gtk::ListItem) {
    let source = gtk::DragSource::new();
    source.set_actions(gdk::DragAction::MOVE);
    let weak = item.downgrade();
    source.connect_prepare(move |_, _, _| {
        let position = playlist_position(&weak.upgrade()?)?;
        crate::debug_log!("playlist-debug: drag start from={position}");
        Some(gdk::ContentProvider::for_value(&position.to_value()))
    });
    cell.add_controller(source);

    let target = gtk::DropTarget::new(u32::static_type(), gdk::DragAction::MOVE);
    let weak = item.downgrade();
    target.connect_drop(move |target, value, _, _| {
        let (Some(item), Some(widget), Ok(from)) = (weak.upgrade(), target.widget(), value.get::<u32>()) else { return false };
        let Some(to) = playlist_position(&item) else { return false };
        crate::debug_log!("playlist-debug: drop from={from} to={to}");
        // Moving items changes the order by hand, so the list is no longer sorted by any column.
        if let Some(view) = widget.ancestor(gtk::ColumnView::static_type()).and_downcast::<gtk::ColumnView>() {
            view.sort_by_column(None::<&gtk::ColumnViewColumn>, gtk::SortType::Ascending);
        }
        widget.activate_action("win.playlist-move", Some(&(from, to).to_variant())).is_ok()
    });
    cell.add_controller(target);
}

/// Gives a row the menu of its item.
fn attach_row_menu(row: &gtk::Widget, item: &gtk::ListItem, settings: &Settings) {
    let click = gtk::GestureClick::new();
    click.set_button(gdk::BUTTON_SECONDARY);
    // The cell's own selection gesture would otherwise get the press first.
    click.set_propagation_phase(gtk::PropagationPhase::Capture);
    let weak = item.downgrade();
    let menu_settings = settings.clone();
    click.connect_pressed(move |gesture, _, x, y| {
        let (Some(item), Some(widget)) = (weak.upgrade(), gesture.widget()) else { return };
        let Some(path) = item.item().and_downcast::<gtk::StringObject>() else { return };
        gesture.set_state(gtk::EventSequenceState::Claimed);
        let Some(position) = playlist_position(&item) else { return };
        crate::debug_log!("playlist-debug: context menu position={position}");
        let menu = row_menu(&menu_settings, position, &path.string());
        // The row lays out only its own cells, so the menu belongs to the view, at the click's place in it.
        let Some(view) = widget.ancestor(gtk::ColumnView::static_type()) else { return };
        let Some(point) = widget.compute_point(&view, &gtk::graphene::Point::new(x as f32, y as f32)) else { return };
        popup_menu(&view, &menu, f64::from(point.x()), f64::from(point.y()));
    });
    row.add_controller(click);
}

/// The menu of an item at `position` in the playlist, whose path is `path`: what the item is played and removed by, its
/// file's actions, and which columns are shown.
fn row_menu(settings: &Settings, position: u32, path: &str) -> gio::Menu {
    let item = |label: &str, action: &str, value: glib::Variant| menus::targeted(label, action, &value);
    let menu = gio::Menu::new();
    let edit = gio::Menu::new();
    edit.append_item(&item("Play", "win.playlist-play-index", position.to_variant()));
    edit.append_item(&item("Remove item", "win.playlist-remove-index", position.to_variant()));
    edit.append_item(&item("Edit title", "win.playlist-edit-title", position.to_variant()));
    menu.append_section(None, &edit);

    let file = gio::Menu::new();
    // A filesystem that cannot delete does not offer to.
    if crate::vfs::capabilities(&Location::from_stored(path)).delete {
        file.append_item(&item("Delete from disk…", "win.playlist-delete", path.to_variant()));
    }
    file.append_item(&item("Copy path to clipboard", "win.copy-path", path.to_variant()));
    file.append_item(&item("Reveal in browser", "win.reveal-path", path.to_variant()));
    let open_with = gio::Menu::new();
    for script in scripts::read_scripts(settings) {
        open_with.append_item(&item(&script.name, "win.playlist-open-with", (script.name.clone(), path.to_owned()).to_variant()));
    }
    file.append_submenu(Some("Open with"), &open_with);
    menu.append_section(None, &file);

    let columns = gio::Menu::new();
    for (_, action, label, _, _) in COLUMNS {
        columns.append_item(&menus::item(label, &format!("win.{action}")));
    }
    menu.append_section(None, &columns);
    menu
}

/// Pops up `menu` at (`x`, `y`) within `parent`, and takes the popover away when it closes.
fn popup_menu(parent: &gtk::Widget, menu: &gio::Menu, x: f64, y: f64) {
    let popover = gtk::PopoverMenu::from_model(Some(menu));
    popover.set_parent(parent);
    popover.set_has_arrow(false);
    popover.set_pointing_to(Some(&gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
    // The item's action runs after the menu closes, so the menu is taken away once that is done.
    popover.connect_closed(|popover| {
        let popover = popover.clone();
        glib::idle_add_local_once(move || popover.unparent());
    });
    popover.popup();
}


/// Keeps the widths of the playlist's columns, so they open as they were left.
fn save_column_widths(view: &gtk::ColumnView, settings: &Settings) {
    let widths: Vec<i32> = view.columns().iter::<gtk::ColumnViewColumn>().flatten().map(|column| column.fixed_width()).collect();
    let _ = settings.set_value("playlist.columns.widths", &widths.to_variant());
}

/// The toolbar under the list. Its buttons act on the playlist, or on the selected item through the actions of the group
/// `playlist`. The search toggle shows the search field above the list, and the buttons that do not fit are collapsed.
fn toolbar(actions: &gio::SimpleActionGroup, search: &gtk::SearchBar) -> Toolbar {
    let search_toggle = gtk::ToggleButton::new();
    search_toggle.set_icon_name("system-search-symbolic");
    search_toggle.set_tooltip_text(Some("Search the playlist"));
    search_toggle.add_css_class("flat");
    search.bind_property("search-mode-enabled", &search_toggle, "active").bidirectional().sync_create().build();

    let save = gio::Menu::new();
    save.append_item(&menus::item("Load", "win.playlist-load"));
    save.append_item(&menus::item("Save", "win.playlist-save-current"));
    save.append_item(&menus::item("Save as...", "win.playlist-save"));
    save.append_item(&menus::item("Load from URL", "win.playlist-load-url"));
    let add = gio::Menu::new();
    add.append_item(&menus::item("Add current item", "win.playlist-add-current"));
    add.append_item(&menus::item("Add file(s)", "win.playlist-add-files"));
    add.append_item(&menus::item("Add directory", "win.playlist-add-directory"));
    let remove = gio::Menu::new();
    remove.append_item(&menus::item("Remove current item", "win.playlist-remove-current"));
    remove.append_item(&menus::item("Remove selected", "playlist.remove-selected"));
    remove.append_item(&menus::item("Remove all", "win.playlist-clear"));

    let slots = vec![
        Slot::Menu { label: "Save / Load", icon: "document-save-symbolic", menu: save },
        Slot::Menu { label: "Add item", icon: "list-add-symbolic", menu: add },
        Slot::Menu { label: "Remove item", icon: "list-remove-symbolic", menu: remove },
        Slot::Button { label: "Play", icon: "media-playback-start-symbolic", action: "playlist.play", toggle: false },
        Slot::Button { label: "Pause", icon: "media-playback-pause-symbolic", action: "win.playlist-pause", toggle: false },
        Slot::Button { label: "Previous Item", icon: "media-skip-backward-symbolic", action: "win.playlist-previous", toggle: false },
        Slot::Button { label: "Next Item", icon: "media-skip-forward-symbolic", action: "win.playlist-next", toggle: false },
        Slot::Button { label: "Repeat", icon: "media-playlist-repeat-symbolic", action: "win.playlist-repeat", toggle: true },
        Slot::Button { label: "Shuffle", icon: "media-playlist-shuffle-symbolic", action: "win.playlist-shuffle", toggle: true },
        Slot::Button { label: "Move item(s) up", icon: "go-up-symbolic", action: "playlist.move-up", toggle: false },
        Slot::Button { label: "Move item(s) down", icon: "go-down-symbolic", action: "playlist.move-down", toggle: false },
        Slot::Button { label: "Move to top", icon: "go-top-symbolic", action: "playlist.move-top", toggle: false },
        Slot::Button { label: "Move to bottom", icon: "go-bottom-symbolic", action: "playlist.move-bottom", toggle: false },
        Slot::Spacer,
    ];
    let toolbar = Toolbar::new(slots, &search_toggle);
    toolbar.widget().insert_action_group("playlist", Some(actions));
    toolbar
}

/// Runs a window action from `view`, which the toolbar's buttons are in.
fn activate(view: &gtk::ColumnView, name: &str, parameter: Option<&glib::Variant>) {
    let _ = view.activate_action(name, parameter);
}

/// The number of items in the playlist.
fn playlist_len() -> u32 {
    playlist::with(|list| list.len() as u32)
}

/// Whether a selection action is enabled, given the playlist positions of the selected items, in order, and the playlist's
/// length.
type Needs = fn(&[u32], u32) -> bool;
/// Runs a selection action, given the view it runs from, the playlist positions of the selected items, in order, and the
/// playlist's length.
type Runs = fn(&gtk::ColumnView, &[u32], u32);

/// Whether the items at `positions` have somewhere to go towards the start: one is not already in the block at the start.
fn can_move_up(positions: &[u32], _: u32) -> bool {
    positions.iter().enumerate().any(|(place, position)| *position as usize != place)
}

/// Whether the items at `positions` have somewhere to go towards the end: one is not already in the block at the end.
fn can_move_down(positions: &[u32], len: u32) -> bool {
    positions.iter().rev().enumerate().any(|(place, position)| *position as usize + place + 1 != len as usize)
}

/// Moves the items at `positions` as a group: `shift` is `up`, `down`, `start` or `end`.
fn move_group(view: &gtk::ColumnView, positions: &[u32], shift: &str) {
    activate(view, "win.playlist-move-items", Some(&(positions.to_vec(), shift).to_variant()));
}

/// The actions on the selected items, in the group `playlist` that the toolbar's buttons and its menu run. Each is enabled
/// only while there is something for it to act on. A move keeps the items selected at their new places, and scrolls the
/// view only if one of them would otherwise be out of sight.
fn selection_actions(selection: &gtk::MultiSelection, view: &gtk::ColumnView) -> gio::SimpleActionGroup {
    let specs: [(&str, Needs, Runs); 6] = [
        ("play", |_, _| true, |view, positions, _| match positions.first() {
            Some(index) => activate(view, "win.playlist-play-index", Some(&index.to_variant())),
            None => activate(view, "win.playlist-play", None),
        }),
        ("remove-selected", |positions, _| !positions.is_empty(), |view, positions, _| {
            let paths: Vec<String> = playlist::with(|list| {
                positions.iter().filter_map(|position| list.order().get(*position as usize)).map(|path| path.to_stored()).collect()
            });
            activate(view, "win.playlist-remove-paths", Some(&paths.to_variant()));
        }),
        ("move-up", can_move_up, |view, positions, _| move_group(view, positions, "up")),
        ("move-down", can_move_down, |view, positions, _| move_group(view, positions, "down")),
        ("move-top", can_move_up, |view, positions, _| move_group(view, positions, "start")),
        ("move-bottom", can_move_down, |view, positions, _| move_group(view, positions, "end")),
    ];
    let group = gio::SimpleActionGroup::new();
    let mut actions = Vec::new();
    for (name, needs, runs) in specs {
        let action = gio::SimpleAction::new(name, None);
        action.connect_activate({
            let (selection, view) = (selection.downgrade(), view.downgrade());
            move |_, _| {
                let (Some(selection), Some(view)) = (selection.upgrade(), view.upgrade()) else { return };
                let positions = selected_positions(&selection);
                crate::debug_log!("playlist-debug: action {name} selected={positions:?} len={}", playlist_len());
                runs(&view, &positions, playlist_len());
                // A change to the playlist keeps the selected items selected at their new places, so they are scrolled
                // into sight from where they are now.
                if name.starts_with("move-") {
                    reveal_rows(&view, &selected_rows(&selection));
                }
            }
        });
        group.add_action(&action);
        actions.push((action, needs));
    }
    let refresh: Rc<dyn Fn()> = Rc::new({
        let selection = selection.downgrade();
        move || {
            let Some(selection) = selection.upgrade() else { return };
            let positions = selected_positions(&selection);
            let len = playlist_len();
            for (action, needs) in &actions {
                action.set_enabled(needs(&positions, len));
            }
        }
    });
    refresh();
    let on_items = refresh.clone();
    selection.connect_selection_changed(move |_, _, _| refresh());
    selection.connect_items_changed(move |_, _, _, _| on_items());
    group
}

/// The playlist position of the item `list_item` shows. The search can leave items out of the view, so a row's own
/// position there is not the item's.
fn playlist_position(list_item: &gtk::ListItem) -> Option<u32> {
    let path = list_item.item().and_downcast::<gtk::StringObject>()?.string();
    path_position(path.as_str())
}

/// The playlist position of the item at `path`, if it is in the playlist.
fn path_position(path: &str) -> Option<u32> {
    playlist::with(|list| list.order().iter().position(|item| item.to_stored() == path)).map(|index| index as u32)
}

/// The rows of the view that are selected, in order.
fn selected_rows(selection: &gtk::MultiSelection) -> Vec<u32> {
    let rows = selection.selection();
    (0..rows.size()).map(|nth| rows.nth(nth as u32)).collect()
}

/// The paths of the selected items.
fn selected_paths(selection: &gtk::MultiSelection) -> HashSet<String> {
    selected_rows(selection)
        .into_iter()
        .filter_map(|row| selection.item(row).and_downcast::<gtk::StringObject>())
        .map(|path| path.string().to_string())
        .collect()
}

/// The playlist positions of the selected items, in order.
fn selected_positions(selection: &gtk::MultiSelection) -> Vec<u32> {
    let paths = selected_paths(selection);
    if paths.is_empty() {
        return Vec::new();
    }
    playlist::with(|list| {
        list.order().iter().enumerate().filter(|(_, path)| paths.contains(&path.to_stored())).map(|(index, _)| index as u32).collect()
    })
}

/// Selects the rows that show the items at `paths`, and only those. Returns their rows, in order.
fn reselect(selection: &gtk::MultiSelection, paths: &HashSet<String>) -> Vec<u32> {
    let rows: Vec<u32> = (0..selection.n_items())
        .filter(|row| selection.item(*row).and_downcast::<gtk::StringObject>().is_some_and(|path| paths.contains(path.string().as_str())))
        .collect();
    let chosen = gtk::Bitset::new_empty();
    for row in &rows {
        chosen.add(*row);
    }
    selection.set_selection(&chosen, &gtk::Bitset::new_range(0, selection.n_items()));
    rows
}

/// Scrolls the view, as little as it can, so that the first and last of `rows` are in sight, if one is not already.
/// Rows are all as tall as the view's height shared out among them.
fn reveal_rows(view: &gtk::ColumnView, rows: &[u32]) {
    let (Some(first), Some(last)) = (rows.iter().min().copied(), rows.iter().max().copied()) else { return };
    let total = view.model().map_or(0, |model| model.n_items());
    let Some(adjustment) = view.vadjustment().filter(|_| total > 0) else { return };
    let row_height = adjustment.upper() / f64::from(total);
    let (top, bottom) = (adjustment.value(), adjustment.value() + adjustment.page_size());
    let target = if f64::from(first) * row_height < top {
        first
    } else if f64::from(last + 1) * row_height > bottom {
        last
    } else {
        return;
    };
    view.scroll_to(target, None::<&gtk::ColumnViewColumn>, gtk::ListScrollFlags::NONE, None);
}

#[cfg(test)]
mod tests {
    use super::length_text;

    #[test]
    fn lengths_under_an_hour_are_minutes_and_seconds() {
        assert_eq!(length_text(Some(0.0)), "00:00");
        assert_eq!(length_text(Some(65.0)), "01:05");
        assert_eq!(length_text(Some(3599.0)), "59:59");
        assert_eq!(length_text(Some(3599.6)), "01:00:00");
        assert_eq!(length_text(Some(3725.0)), "01:02:05");
        assert_eq!(length_text(None), "--:--");
        assert_eq!(length_text(Some(-1.0)), "--:--");
    }
}
