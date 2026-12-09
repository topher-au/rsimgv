//! The Viewing History dialog: the pictures and videos that have been viewed in a table of their file names, how many
//! times each has been viewed and how long it has been watched. A click on a column's heading sorts the table by it, and
//! the sort is kept for the next time. A search filters the table by name. Selecting a row shows that file's history in
//! detail, and activating it (a double-click) opens the file in the viewer.
//!
//! The history is kept by `storage::watch_history`, and shared by every window.

use std::cell::RefCell;
use std::cmp::Ordering;
use std::collections::HashMap;
use std::rc::Rc;

use gtk::pango::EllipsizeMode;
use gtk::prelude::*;
use gtk::{gio, glib};

use adw::prelude::{AdwDialogExt, AlertDialogExt};

use crate::vfs::Location;
use crate::storage::watch_history::{format_duration, rating_text, WatchEntry, WatchHistory};

use super::window::{Destination, Window};

/// One column of the table: the part of a watch entry it shows and sorts by.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Column {
    Filename,
    Views,
    Watched,
}

impl Column {
    /// The column's name in the settings.
    fn id(self) -> &'static str {
        match self {
            Self::Filename => "filename",
            Self::Views => "views",
            Self::Watched => "watched",
        }
    }

    /// The column that has the setting value `id`.
    fn from_id(id: &str) -> Option<Self> {
        [Self::Filename, Self::Views, Self::Watched].into_iter().find(|column| column.id() == id)
    }

    /// The column's heading.
    fn title(self) -> &'static str {
        match self {
            Self::Filename => "Filename",
            Self::Views => "Watch Count",
            Self::Watched => "Total Time",
        }
    }
}

/// Shows the viewing history over `parent`.
pub fn present(parent: &Window, history: &'static WatchHistory, settings: Option<&crate::settings::Settings>) {
    let entries = match history.recent(500) {
        Ok(entries) => entries,
        Err(err) => {
            eprintln!("rsimgv: could not read the viewing history: {err}");
            Vec::new()
        }
    };
    // The table holds each entry's content hash, so sorting and cells find the rest of the entry here. A hash is the
    // history's key, so no entry is lost.
    let by_hash: Rc<HashMap<String, WatchEntry>> =
        Rc::new(entries.iter().map(|entry| (entry.hash.clone(), entry.clone())).collect());
    let store = gio::ListStore::new::<gtk::StringObject>();
    for entry in &entries {
        store.append(&gtk::StringObject::new(&entry.hash));
    }

    let query = Rc::new(RefCell::new(String::new()));
    let filter = gtk::CustomFilter::new({
        let (by_hash, query) = (by_hash.clone(), query.clone());
        move |object| {
            let query = query.borrow();
            query.is_empty() || entry_for(&by_hash, object).is_some_and(|entry| matches(entry, &query))
        }
    });
    let filtered = gtk::FilterListModel::new(Some(store.clone()), Some(filter.clone()));
    let sorted = gtk::SortListModel::new(Some(filtered), None::<gtk::Sorter>);
    // Nothing is selected until a row is clicked. One selected row has its history shown in detail, and any number can be
    // forgotten together.
    let selection = gtk::MultiSelection::new(Some(sorted.clone()));
    let view = gtk::ColumnView::new(Some(selection.clone()));
    // The view sorts by the column headings, so its sorter is what sorts the rows. An entry is newest first until a
    // heading is clicked, as the history comes in that order.
    if let Some(sorter) = view.sorter() {
        sorted.set_sorter(Some(&sorter));
    }
    view.add_css_class("data-table");
    view.set_single_click_activate(false);
    for column in [Column::Filename, Column::Views, Column::Watched] {
        let factory = cell_factory(column, by_hash.clone());
        let table_column = gtk::ColumnViewColumn::new(Some(column.title()), Some(factory));
        table_column.set_id(Some(column.id()));
        table_column.set_resizable(true);
        table_column.set_expand(column == Column::Filename);
        table_column.set_sorter(Some(&column_sorter(column, by_hash.clone())));
        view.append_column(&table_column);
    }
    if let Some(settings) = settings {
        restore_sort(&view, settings);
        if let Some(sorter) = view.sorter().and_downcast::<gtk::ColumnViewSorter>() {
            let (weak, settings) = (view.downgrade(), settings.clone());
            sorter.connect_changed(move |_, _| {
                if let Some(view) = weak.upgrade() {
                    save_sort(&view, &settings);
                }
            });
        }
    }

    let scrolled = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Automatic)
        .vexpand(true)
        .child(&view)
        .build();
    let empty = adw::StatusPage::builder()
        .icon_name("document-open-recent-symbolic")
        .title("No Viewing History")
        .description("Pictures and videos you view will be listed here.")
        .vexpand(true)
        .build();
    let detail = Detail::new();
    let table = gtk::Box::new(gtk::Orientation::Vertical, 0);
    table.append(&scrolled);
    table.append(&detail.root);
    let stack = gtk::Stack::new();
    stack.add_named(&table, Some("table"));
    stack.add_named(&empty, Some("empty"));
    stack.set_visible_child_name(if entries.is_empty() { "empty" } else { "table" });

    let clear = gtk::Button::from_icon_name("user-trash-symbolic");
    clear.set_tooltip_text(Some("Clear Viewing History"));
    clear.set_sensitive(!entries.is_empty());
    clear.add_css_class("flat");
    let forget = gtk::Button::from_icon_name("edit-delete-symbolic");
    forget.set_tooltip_text(Some("Reset the History of the Selected Files"));
    forget.set_sensitive(false);
    forget.add_css_class("flat");
    let search_button = gtk::ToggleButton::new();
    search_button.set_icon_name("system-search-symbolic");
    search_button.set_tooltip_text(Some("Search (Ctrl+F)"));
    search_button.set_sensitive(!entries.is_empty());
    let header = adw::HeaderBar::new();
    header.set_title_widget(Some(&adw::WindowTitle::new("Viewing History", "")));
    header.pack_start(&clear);
    header.pack_start(&forget);
    header.pack_end(&search_button);

    let search_entry = gtk::SearchEntry::new();
    search_entry.set_placeholder_text(Some("Search by name or folder"));
    search_entry.set_hexpand(true);
    let search_bar = gtk::SearchBar::new();
    search_bar.set_child(Some(&search_entry));
    search_bar.connect_entry(&search_entry);
    search_bar.set_key_capture_widget(Some(&view));
    search_button.bind_property("active", &search_bar, "search-mode-enabled").bidirectional().sync_create().build();
    search_entry.connect_search_changed({
        let (query, filter) = (query.clone(), filter.clone());
        move |entry| {
            *query.borrow_mut() = entry.text().to_lowercase();
            filter.changed(gtk::FilterChange::Different);
        }
    });

    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&header);
    toolbar.add_top_bar(&search_bar);
    toolbar.set_content(Some(&stack));
    let dialog = adw::Dialog::builder().content_width(680).content_height(560).child(&toolbar).build();
    // A click selects a row and shows its history; activating it, with a double-click or Enter, opens the file.
    selection.connect_selection_changed({
        let (by_hash, detail, forget) = (by_hash.clone(), detail.clone(), forget.clone());
        move |selection, _, _| {
            let hashes = selected_hashes(selection);
            forget.set_sensitive(!hashes.is_empty());
            let entry = if let [hash] = hashes.as_slice() { by_hash.get(hash) } else { None };
            detail.show(entry, history);
        }
    });
    forget.connect_clicked({
        let (weak, store, selection, detail) = (parent.downgrade(), store.clone(), selection.clone(), detail.clone());
        move |button| {
            let hashes = selected_hashes(&selection);
            if hashes.is_empty() {
                return;
            }
            let confirm = adw::AlertDialog::new(
                Some(&if hashes.len() == 1 { "Reset the History of This File?".to_owned() } else { format!("Reset the History of These {} Files?", hashes.len()) }),
                Some("How many times and how long each has been watched, and which parts of a video have been watched, will be forgotten. Ratings are kept."),
            );
            confirm.add_response("cancel", "Cancel");
            confirm.add_response("reset", "Reset");
            confirm.set_response_appearance("reset", adw::ResponseAppearance::Destructive);
            confirm.set_default_response(Some("cancel"));
            confirm.set_close_response("cancel");
            confirm.connect_response(Some("reset"), {
                let (weak, store, detail) = (weak.clone(), store.clone(), detail.clone());
                move |confirm, _| {
                    if let Err(err) = history.forget(&hashes) {
                        eprintln!("rsimgv: could not reset the viewing history: {err}");
                        return;
                    }
                    confirm.close();
                    // The rows go from the table, which also empties the selection and so the detail.
                    for position in (0..store.n_items()).rev() {
                        if store.item(position).and_downcast::<gtk::StringObject>().is_some_and(|object| hashes.iter().any(|hash| *hash == object.string())) {
                            store.remove(position);
                        }
                    }
                    detail.show(None, history);
                    if let Some(window) = weak.upgrade() {
                        window.forget_watch(&hashes);
                    }
                }
            });
            confirm.present(Some(button));
        }
    });
    view.connect_activate({
        let weak = parent.downgrade();
        let entries = by_hash.clone();
        let dialog = dialog.clone();
        move |view, position| {
            let Some(hash) = view.model().and_then(|model| model.item(position)).and_downcast::<gtk::StringObject>() else {
                return;
            };
            let Some(entry) = entries.get(hash.string().as_str()) else { return };
            if gone(&entry.path) {
                return;
            }
            if let Some(window) = weak.upgrade() {
                window.open_path(&entry.path, Destination::CurrentTab, false);
                dialog.close();
            }
        }
    });

    clear.connect_clicked({
        let stack = stack.clone();
        let store = store.clone();
        let (clear, search_button, detail) = (clear.clone(), search_button.clone(), detail.clone());
        let (weak, by_hash) = (parent.downgrade(), by_hash.clone());
        move |button| {
            let confirm = adw::AlertDialog::new(
                Some("Clear the Viewing History?"),
                Some("How many times and how long each picture and video has been watched will be forgotten."),
            );
            confirm.add_response("cancel", "Cancel");
            confirm.add_response("clear", "Clear");
            confirm.set_response_appearance("clear", adw::ResponseAppearance::Destructive);
            confirm.set_default_response(Some("cancel"));
            confirm.set_close_response("cancel");
            confirm.connect_response(Some("clear"), {
                let stack = stack.clone();
                let store = store.clone();
                let (clear, search_button, detail) = (clear.clone(), search_button.clone(), detail.clone());
                let (weak, by_hash) = (weak.clone(), by_hash.clone());
                move |confirm, _| {
                    if let Err(err) = history.clear() {
                        eprintln!("rsimgv: could not clear the viewing history: {err}");
                        return;
                    }
                    confirm.close();
                    store.remove_all();
                    stack.set_visible_child_name("empty");
                    clear.set_sensitive(false);
                    search_button.set_active(false);
                    search_button.set_sensitive(false);
                    detail.show(None, history);
                    if let Some(window) = weak.upgrade() {
                        window.forget_watch(&by_hash.keys().cloned().collect::<Vec<_>>());
                    }
                }
            });
            confirm.present(Some(button));
        }
    });

    dialog.present(Some(parent));
}

/// The content hashes of the rows selected in the table.
fn selected_hashes(selection: &gtk::MultiSelection) -> Vec<String> {
    let selected = selection.selection();
    (0..selection.n_items())
        .filter(|&position| selected.contains(position))
        .filter_map(|position| selection.item(position).and_downcast::<gtk::StringObject>())
        .map(|object| object.string().to_string())
        .collect()
}

/// One column's cells, which are labels showing that part of the entry.
fn cell_factory(column: Column, entries: Rc<HashMap<String, WatchEntry>>) -> gtk::SignalListItemFactory {
    let factory = gtk::SignalListItemFactory::new();
    factory.connect_setup(move |_, item| {
        let Some(item) = item.downcast_ref::<gtk::ListItem>() else { return };
        let label = gtk::Label::new(None);
        label.set_margin_start(6);
        label.set_margin_end(6);
        label.set_xalign(if column == Column::Filename { 0.0 } else { 1.0 });
        label.set_ellipsize(if column == Column::Filename { EllipsizeMode::Middle } else { EllipsizeMode::End });
        item.set_child(Some(&label));
    });
    factory.connect_bind(move |_, item| {
        let Some(item) = item.downcast_ref::<gtk::ListItem>() else { return };
        let (Some(label), Some(string)) =
            (item.child().and_downcast::<gtk::Label>(), item.item().and_downcast::<gtk::StringObject>())
        else {
            return;
        };
        let Some(entry) = entries.get(string.string().as_str()) else { return };
        match column {
            Column::Filename => {
                label.set_text(&filename(entry));
                label.set_tooltip_text(Some(&tooltip(entry)));
                if !gone(&entry.path) {
                    label.remove_css_class("dim-label");
                } else {
                    label.add_css_class("dim-label");
                }
            }
            Column::Views => label.set_text(&entry.views.to_string()),
            Column::Watched => label.set_text(&format_duration(entry.watched_seconds)),
        }
    });
    factory
}

/// The sorter of one column: it compares entries by that column's value.
fn column_sorter(column: Column, entries: Rc<HashMap<String, WatchEntry>>) -> gtk::CustomSorter {
    gtk::CustomSorter::new(move |left, right| {
        let (Some(left), Some(right)) = (entry_for(&entries, left), entry_for(&entries, right)) else {
            return gtk::Ordering::Equal;
        };
        let order = match column {
            // Names sort without regard to case, and files sharing a name sort by their folder.
            Column::Filename => filename(left)
                .to_lowercase()
                .cmp(&filename(right).to_lowercase())
                .then_with(|| left.path.cmp(&right.path)),
            Column::Views => left.views.cmp(&right.views),
            Column::Watched => left.watched_seconds.total_cmp(&right.watched_seconds),
        };
        match order {
            Ordering::Less => gtk::Ordering::Smaller,
            Ordering::Equal => gtk::Ordering::Equal,
            Ordering::Greater => gtk::Ordering::Larger,
        }
    })
}

/// The entry a row stands for, from the content hash the table holds.
fn entry_for<'a>(entries: &'a HashMap<String, WatchEntry>, object: &glib::Object) -> Option<&'a WatchEntry> {
    let hash = object.downcast_ref::<gtk::StringObject>()?;
    entries.get(hash.string().as_str())
}

/// Whether the file at `location` is known not to be there: a remote file nothing is known of may be.
fn gone(location: &Location) -> bool {
    match crate::fs::known_dir(location) {
        Some(is_dir) => is_dir,
        None => location.is_local(),
    }
}

/// The entry's file name, or its whole path when it has none.
fn filename(entry: &WatchEntry) -> String {
    entry.path.name()
}

/// The entry's path, and when it was last viewed, or that it is no longer there.
fn tooltip(entry: &WatchEntry) -> String {
    if gone(&entry.path) {
        return format!("{} is no longer there", entry.path.display());
    }
    let last = glib::DateTime::from_unix_local(entry.last_viewed)
        .ok()
        .and_then(|time| time.format("%Y-%m-%d %H:%M").ok())
        .map_or_else(String::new, |time| format!("\nLast viewed {time}"));
    format!("{}{last}", entry.path.display())
}

/// Whether `entry`'s path contains `query`, which is lower case, without regard to case.
fn matches(entry: &WatchEntry, query: &str) -> bool {
    entry.path.display().to_string().to_lowercase().contains(query)
}

/// Sorts the table as the settings say it was last sorted, if it was.
fn restore_sort(view: &gtk::ColumnView, settings: &crate::settings::Settings) {
    let Some(column) = Column::from_id(&settings.string("history.dialog-sort-column")) else { return };
    let Some(table_column) = view.columns().iter::<gtk::ColumnViewColumn>().flatten().find(|c| c.id().as_deref() == Some(column.id())) else {
        return;
    };
    let order = if settings.boolean("history.dialog-sort-descending") { gtk::SortType::Descending } else { gtk::SortType::Ascending };
    view.sort_by_column(Some(&table_column), order);
}

/// Keeps the column and direction the table is sorted by in the settings.
fn save_sort(view: &gtk::ColumnView, settings: &crate::settings::Settings) {
    let Some(sorter) = view.sorter().and_downcast::<gtk::ColumnViewSorter>() else { return };
    let column = sorter.primary_sort_column().and_then(|column| column.id()).unwrap_or_else(|| "none".into());
    let descending = sorter.primary_sort_order() == gtk::SortType::Descending;
    if let Err(err) = settings.set_string("history.dialog-sort-column", &column) {
        eprintln!("rsimgv: could not keep the viewing history's sort: {err}");
    }
    if let Err(err) = settings.set_boolean("history.dialog-sort-descending", descending) {
        eprintln!("rsimgv: could not keep the viewing history's sort: {err}");
    }
}

/// The panel under the table with the history of the selected file in detail.
#[derive(Clone)]
struct Detail {
    root: gtk::Box,
    grid: gtk::Grid,
    plays: gtk::Label,
}

impl Detail {
    fn new() -> Self {
        let grid = gtk::Grid::builder().column_spacing(12).row_spacing(4).margin_top(8).margin_bottom(8).margin_start(12).margin_end(12).build();
        let plays = gtk::Label::builder().xalign(0.0).yalign(0.0).selectable(true).wrap(true).build();
        let plays_scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .min_content_height(80)
            .max_content_height(140)
            .propagate_natural_height(true)
            .margin_start(12)
            .margin_end(12)
            .margin_bottom(8)
            .child(&plays)
            .build();
        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        root.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        root.append(&grid);
        root.append(&plays_scroll);
        root.set_visible(false);
        Self { root, grid, plays }
    }

    /// Shows the history of `entry`, or hides the panel for `None`.
    fn show(&self, entry: Option<&WatchEntry>, history: &WatchHistory) {
        let Some(entry) = entry else {
            self.root.set_visible(false);
            return;
        };
        while let Some(child) = self.grid.first_child() {
            self.grid.remove(&child);
        }
        let time = |seconds: i64| {
            glib::DateTime::from_unix_local(seconds)
                .ok()
                .and_then(|time| time.format("%Y-%m-%d %H:%M").ok())
                .map_or_else(String::new, |time| time.to_string())
        };
        let rating = history.rating(&entry.hash).ok().flatten().map_or_else(|| "Not rated".to_owned(), rating_text);
        let rows = [
            ("Path", entry.path.display().to_string()),
            ("Rating", rating),
            ("Watch count", entry.views.to_string()),
            ("Total time", format_duration(entry.watched_seconds)),
            ("First viewed", time(entry.first_viewed)),
            ("Last viewed", time(entry.last_viewed)),
        ];
        for (row, (name, value)) in rows.iter().enumerate() {
            let name_label = gtk::Label::builder().label(*name).xalign(1.0).yalign(0.0).css_classes(["dim-label"]).build();
            let value_label = gtk::Label::builder()
                .label(value)
                .xalign(0.0)
                .selectable(true)
                .ellipsize(EllipsizeMode::Middle)
                .hexpand(true)
                .build();
            self.grid.attach(&name_label, 0, row as i32, 1, 1);
            self.grid.attach(&value_label, 1, row as i32, 1, 1);
        }
        let plays = history.plays(&entry.hash).unwrap_or_default();
        let text = if plays.is_empty() {
            "No individual views are recorded.".to_owned()
        } else {
            let lines: Vec<String> = plays.iter().rev().map(|at| time(*at)).collect();
            format!("Views, newest first:\n{}", lines.join("\n"))
        };
        self.plays.set_text(&text);
        self.root.set_visible(true);
    }
}
