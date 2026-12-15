//! The tag editor: a modal over a window showing the tags the item in front of the user has and every tag its
//! filesystem offers, with a search over the offered ones. Checking a tag gives it to the item, unchecking or
//! taking a chip away takes it off, and a new name can be added. Saving gives the item exactly the tags left
//! checked, through its filesystem's `set_tags`.

use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::rc::Rc;

use gtk::prelude::*;
use gtk::glib;

use adw::prelude::AdwDialogExt;

use crate::vfs::{self, Location};

use super::window::Window;

/// The tags the item at `location` has and could be given, ready to be edited over `parent`. Asking the
/// filesystem for them happens in the background, as a server may be slow to answer.
pub fn present(parent: &Window, location: Location) {
    let weak = parent.downgrade();
    glib::spawn_future_local(async move {
        let stat = vfs::stat(&location).await;
        let available = vfs::available_tags(&location).await;
        // A file its own filesystem knows no tags of may have some elsewhere, found by what it is.
        let enriched = vfs::enrich(&location).await;
        let Some(window) = weak.upgrade() else { return };
        match (stat, available) {
            (Ok(stat), Ok(available)) => {
                let current = if stat.tags.is_empty() {
                    enriched.map_or_else(Vec::new, |enriched| enriched.tags)
                } else {
                    stat.tags
                };
                show(&window, location, current, available)
            }
            (Err(err), _) | (_, Err(err)) => {
                window.notify_error(&format!("Could not read the tags of this item: {err}"))
            }
        }
    });
}

/// The editor itself, over `parent`: the item's current tags as chips that can be taken away, every tag on
/// offer as a checkable list filtered by the search, a way to name a new one, and Save and Cancel.
fn show(parent: &Window, location: Location, current: Vec<String>, available: Vec<String>) {
    let initial: BTreeSet<String> = current.iter().cloned().collect();
    let selected: Rc<RefCell<BTreeSet<String>>> = Rc::new(RefCell::new(initial.clone()));
    // Every tag on offer: what the filesystem offers, and the item's own that it did not offer, sorted by name.
    let mut offered: Vec<String> = available;
    for tag in &current {
        if !offered.contains(tag) {
            offered.push(tag.clone());
        }
    }
    offered.sort_by(|a, b| a.to_lowercase().cmp(&b.to_lowercase()).then(a.cmp(b)));
    let names = Rc::new(RefCell::new(offered));
    let store = gtk::StringList::new(&names.borrow().iter().map(String::as_str).collect::<Vec<_>>());
    let query = Rc::new(RefCell::new(String::new()));
    let filter = gtk::CustomFilter::new({
        let query = query.clone();
        move |object| {
            let query = query.borrow();
            query.is_empty()
                || object
                    .downcast_ref::<gtk::StringObject>()
                    .is_some_and(|object| object.string().to_lowercase().contains(query.as_str()))
        }
    });
    let filtered = gtk::FilterListModel::new(Some(store.clone()), Some(filter.clone()));
    let list = gtk::ListView::new(Some(gtk::NoSelection::new(Some(filtered.clone()))), None::<gtk::SignalListItemFactory>);

    let chips = gtk::FlowBox::new();
    chips.set_selection_mode(gtk::SelectionMode::None);
    chips.set_homogeneous(false);
    chips.set_row_spacing(6);
    chips.set_column_spacing(6);
    let chip_widgets: Rc<RefCell<Vec<gtk::Widget>>> = Rc::new(RefCell::new(Vec::new()));
    let save = gtk::Button::with_label("Save");
    save.add_css_class("suggested-action");
    save.set_sensitive(false);

    // Rebuilds the chips from what is selected, and how the dialog stands against how it opened.
    let render_chips: Rc<dyn Fn()> = {
        let (selected, chips, chip_widgets, save) = (selected.clone(), chips.clone(), chip_widgets.clone(), save.clone());
        let (initial, filter) = (initial.clone(), filter.clone());
        Rc::new(move || {
            for widget in chip_widgets.borrow_mut().drain(..) {
                chips.remove(&widget);
            }
            for tag in selected.borrow().iter() {
                let button = chip(tag, {
                    let (selected, filter) = (selected.clone(), filter.clone());
                    move |tag: &str| {
                        selected.borrow_mut().remove(tag);
                        // The list is bound again from the selection, so its checks follow.
                        filter.changed(gtk::FilterChange::Different);
                    }
                });
                chips.append(&button);
                chip_widgets.borrow_mut().push(button.clone().upcast());
            }
            save.set_sensitive(*selected.borrow() != initial);
        })
    };

    // One row per tag: a check button, reflecting the selection each time it is bound.
    let applying = Rc::new(Cell::new(false));
    let factory = gtk::SignalListItemFactory::new();
    factory.connect_setup({
        let (selected, applying, render_chips) = (selected.clone(), applying.clone(), render_chips.clone());
        move |_, item| {
            let Some(item) = item.downcast_ref::<gtk::ListItem>() else { return };
            let check = gtk::CheckButton::new();
            let entry = item.downgrade();
            let (selected, applying, render_chips) = (selected.clone(), applying.clone(), render_chips.clone());
            check.connect_toggled(move |check| {
                if applying.get() {
                    return;
                }
                let Some(name) = entry
                    .upgrade()
                    .and_then(|item| item.item().and_downcast::<gtk::StringObject>())
                    .map(|object| object.string().to_string())
                else {
                    return;
                };
                if check.is_active() {
                    selected.borrow_mut().insert(name);
                } else {
                    selected.borrow_mut().remove(&name);
                }
                render_chips();
            });
            item.set_child(Some(&check));
        }
    });
    factory.connect_bind({
        let (selected, applying) = (selected.clone(), applying.clone());
        move |_, item| {
            let (Some(item), Some(name), Some(check)) = (
                item.downcast_ref::<gtk::ListItem>(),
                item.downcast_ref::<gtk::ListItem>().and_then(|item| item.item()).and_then(|object| object.downcast::<gtk::StringObject>().ok()),
                item.downcast_ref::<gtk::ListItem>().and_then(|item| item.child()).and_then(|child| child.downcast::<gtk::CheckButton>().ok()),
            ) else {
                return;
            };
            let _ = item;
            applying.set(true);
            check.set_label(Some(&name.string()));
            check.set_active(selected.borrow().contains(name.string().as_str()));
            applying.set(false);
        }
    });
    list.set_factory(Some(&factory));

    let search_entry = gtk::SearchEntry::new();
    search_entry.set_placeholder_text(Some("Search tags"));
    search_entry.set_hexpand(true);
    search_entry.connect_search_changed({
        let (query, filter) = (query.clone(), filter.clone());
        move |entry| {
            *query.borrow_mut() = entry.text().to_lowercase();
            filter.changed(gtk::FilterChange::Different);
        }
    });

    let new_entry = gtk::Entry::new();
    new_entry.set_placeholder_text(Some("New tag"));
    new_entry.set_hexpand(true);
    let add = gtk::Button::with_label("Add");
    let add_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    add_row.append(&new_entry);
    add_row.append(&add);

    let current_label = gtk::Label::builder()
        .label("Tags on this item")
        .xalign(0.0)
        .css_classes(["title-4"])
        .margin_top(12)
        .margin_bottom(6)
        .build();
    let available_label = gtk::Label::builder()
        .label("All tags")
        .xalign(0.0)
        .css_classes(["title-4"])
        .margin_top(12)
        .margin_bottom(6)
        .build();
    let scrolled = gtk::ScrolledWindow::builder().child(&list).vexpand(true).min_content_height(160).build();
    let body = gtk::Box::new(gtk::Orientation::Vertical, 0);
    body.set_margin_start(12);
    body.set_margin_end(12);
    body.set_margin_bottom(12);
    body.append(&current_label);
    body.append(&chips);
    body.append(&available_label);
    body.append(&search_entry);
    body.append(&scrolled);
    body.append(&add_row);

    let filename = location.file_name().map_or_else(String::new, |name| name.to_string_lossy().into_owned());
    let header = adw::HeaderBar::new();
    header.set_title_widget(Some(&adw::WindowTitle::new("Edit Tags", &filename)));
    let cancel = gtk::Button::with_label("Cancel");
    header.pack_start(&cancel);
    header.pack_end(&save);
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&header);
    toolbar.set_content(Some(&body));
    let dialog = adw::Dialog::builder().content_width(520).content_height(560).child(&toolbar).build();

    render_chips();

    // Adding a name offers it and checks it, so it is given to the item on saving, made there if need be.
    let add_tag = {
        let (selected, names, store, filter) = (selected.clone(), names.clone(), store.clone(), filter.clone());
        let (render_chips, new_entry) = (render_chips.clone(), new_entry.clone());
        move || {
            let name = new_entry.text().trim().to_owned();
            if name.is_empty() {
                return;
            }
            if !names.borrow().iter().any(|offered| offered == &name) {
                names.borrow_mut().push(name.clone());
                store.append(&name);
            }
            selected.borrow_mut().insert(name);
            filter.changed(gtk::FilterChange::Different);
            render_chips();
            new_entry.set_text("");
        }
    };
    let add_tag = Rc::new(add_tag);
    add.connect_clicked({
        let add_tag = add_tag.clone();
        move |_| add_tag()
    });
    new_entry.connect_activate({
        let add_tag = add_tag.clone();
        move |_| add_tag()
    });

    cancel.connect_clicked({
        let dialog = dialog.clone();
        move |_| {
            dialog.close();
        }
    });
    save.connect_clicked({
        let (dialog, parent, location, selected, save, cancel, add) =
            (dialog.clone(), parent.downgrade(), location.clone(), selected.clone(), save.clone(), cancel.clone(), add.clone());
        move |_| {
            let tags: Vec<String> = selected.borrow().iter().cloned().collect();
            save.set_sensitive(false);
            cancel.set_sensitive(false);
            add.set_sensitive(false);
            let (dialog, parent, location, save, cancel, add) =
                (dialog.clone(), parent.clone(), location.clone(), save.clone(), cancel.clone(), add.clone());
            glib::spawn_future_local(async move {
                match vfs::set_tags(&location, &tags).await {
                    Ok(()) => {
                        if let Some(window) = parent.upgrade() {
                            window.notify("Tags updated");
                            window.tags_changed(&location, tags);
                        }
                        dialog.close();
                    }
                    Err(err) => {
                        if let Some(window) = parent.upgrade() {
                            window.notify_error(&format!("Could not update the tags: {err}"));
                        }
                        save.set_sensitive(true);
                        cancel.set_sensitive(true);
                        add.set_sensitive(true);
                    }
                }
            });
        }
    });
    dialog.present(Some(parent));
}

/// A chip for one of the item's tags: its name, and a way to take it off.
fn chip(tag: &str, removed: impl Fn(&str) + 'static) -> gtk::Button {
    let label = gtk::Label::new(Some(tag));
    let close = gtk::Image::from_icon_name("window-close-symbolic");
    close.set_pixel_size(12);
    let content = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    content.append(&label);
    content.append(&close);
    let button = gtk::Button::new();
    button.set_child(Some(&content));
    button.add_css_class("pill");
    let tag = tag.to_owned();
    button.connect_clicked(move |_| removed(&tag));
    button
}
