//! The editors for a file's tags and performers: a modal over a window showing what the item in front of the
//! user has of them and every one its filesystem offers, with a search over the offered ones. The search has
//! the focus when the dialog opens, its first result highlighted: pressing Enter gives that one to the item —
//! or, when the search names none there is, the `Add … "…"` result makes a new one — and clears the search.
//! Checking one likewise gives it, and unchecking or taking a chip away takes it off. Saving gives the item
//! exactly the ones left checked, through its filesystem's `set_tags` or `set_performers`.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeSet, HashMap};
use std::rc::Rc;

use gtk::prelude::*;
use gtk::glib;

use adw::prelude::AdwDialogExt;

use crate::vfs::{self, Location};

use super::window::Window;

/// Marks, in the list's store, the one item that is not a tag: the offer to add the searched name as a new tag,
/// whose real name follows the prefix.
const ADD_PREFIX: &str = "\u{1}add:";

/// The tags the item at `location` has and could be given, ready to be edited over `parent`. Asking the
/// filesystem for them happens in the background, as a server may be slow to answer.
pub fn present(parent: &Window, location: Location) {
    let (weak, parent_weak) = (parent.downgrade(), parent.downgrade());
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
                let save = {
                    let (location, parent) = (location.clone(), parent_weak.clone());
                    Rc::new(move |tags: Vec<String>, done: Rc<dyn Fn(Result<(), String>)>| {
                        let (location, parent) = (location.clone(), parent.clone());
                        glib::spawn_future_local(async move {
                            match vfs::set_tags(&location, &tags).await {
                                Ok(()) => {
                                    if let Some(window) = parent.upgrade() {
                                        window.tags_changed(&location, tags);
                                    }
                                    done(Ok(()));
                                }
                                Err(err) => done(Err(err.to_string())),
                            }
                        });
                    }) as Rc<dyn Fn(Vec<String>, Rc<dyn Fn(Result<(), String>)>)>
                };
                show_string_editor(
                    &window,
                    location,
                    current,
                    available,
                    StringListEditor {
                        title: "Edit Tags",
                        current_label: "Tags on this item",
                        available_label: "All tags",
                        search_placeholder: "Search tags",
                        add_text: |name| format!("Add tag \"{name}\""),
                        saved_message: "Tags updated",
                        error_prefix: "Could not update the tags",
                        save,
                    },
                )
            }
            (Err(err), _) | (_, Err(err)) => {
                window.notify_error(&format!("Could not read the tags of this item: {err}"))
            }
        }
    });
}

/// What one of these editors calls what it edits, and how saving it is done: the title and labels it shows,
/// how its `Add … "…"` result reads, what it says when saved, and the saving itself, whose answer is given to
/// the callback on the main loop.
pub(crate) struct StringListEditor {
    pub title: &'static str,
    pub current_label: &'static str,
    pub available_label: &'static str,
    pub search_placeholder: &'static str,
    pub add_text: fn(&str) -> String,
    pub saved_message: &'static str,
    pub error_prefix: &'static str,
    pub save: Rc<dyn Fn(Vec<String>, Rc<dyn Fn(Result<(), String>)>)>,
}

/// The editor itself, over `parent`: the item's current ones as chips that can be taken away, every one on
/// offer as a checkable list filtered by the search — its first result highlighted, with an `Add … "…"` last
/// result naming none — and Save and Cancel.
pub(crate) fn show_string_editor(
    parent: &Window,
    location: Location,
    current: Vec<String>,
    available: Vec<String>,
    editor: StringListEditor,
) {
    let StringListEditor { title, current_label, available_label, search_placeholder, add_text, saved_message, error_prefix, save: save_fn } =
        editor;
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
    // The `Add tag "…"` item in the store, if the search currently makes one.
    let sentinel: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));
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
    // One result highlighted at a time, the first unless the user moves: the one Enter gives.
    let selection = gtk::SingleSelection::new(Some(filtered.clone()));
    selection.set_can_unselect(false);
    let list = gtk::ListView::new(Some(selection.clone()), None::<gtk::SignalListItemFactory>);
    // The list is moved through with the up and down keys from the search, not tabbed through row by row.
    list.set_focusable(false);

    let chips = gtk::FlowBox::new();
    chips.set_selection_mode(gtk::SelectionMode::None);
    chips.set_homogeneous(false);
    chips.set_row_spacing(6);
    chips.set_column_spacing(6);
    let chip_widgets: Rc<RefCell<Vec<gtk::Widget>>> = Rc::new(RefCell::new(Vec::new()));
    let save = gtk::Button::with_label("Save");
    save.add_css_class("suggested-action");
    save.set_sensitive(false);

    // The check button of each row in the list, by the name it shows, so a change made elsewhere — a chip
    // taken off, a result given by Enter — is shown in its row at once. `applying` marks the setting of one
    // from the selection, so it is not taken for a click.
    let applying = Rc::new(Cell::new(false));
    let checks: Rc<RefCell<HashMap<String, gtk::CheckButton>>> = Rc::new(RefCell::new(HashMap::new()));
    let sync_check: Rc<dyn Fn(&str, bool)> = {
        let (checks, applying) = (checks.clone(), applying.clone());
        Rc::new(move |name: &str, active: bool| {
            if let Some(check) = checks.borrow().get(name) {
                applying.set(true);
                check.set_active(active);
                applying.set(false);
            }
        })
    };

    // Rebuilds the chips from what is selected, and how the dialog stands against how it opened. A chip's ×
    // takes its tag off and rebuilds through this same rendering, reached through a cell set below.
    let render_cell: Rc<RefCell<Option<Rc<dyn Fn()>>>> = Rc::new(RefCell::new(None));
    let render_chips: Rc<dyn Fn()> = {
        let (selected, chips, chip_widgets, save) = (selected.clone(), chips.clone(), chip_widgets.clone(), save.clone());
        let (initial, filter, render_cell, sync_check) =
            (initial.clone(), filter.clone(), render_cell.clone(), sync_check.clone());
        Rc::new(move || {
            for widget in chip_widgets.borrow_mut().drain(..) {
                chips.remove(&widget);
            }
            for tag in selected.borrow().iter() {
                let button = chip(tag, {
                    let (selected, filter, render_cell, sync_check) =
                        (selected.clone(), filter.clone(), render_cell.clone(), sync_check.clone());
                    move |tag: &str| {
                        selected.borrow_mut().remove(tag);
                        sync_check(tag, false);
                        filter.changed(gtk::FilterChange::Different);
                        if let Some(render) = render_cell.borrow().clone() {
                            render();
                        }
                    }
                });
                chips.append(&button);
                chip_widgets.borrow_mut().push(button.clone().upcast());
            }
            save.set_sensitive(*selected.borrow() != initial);
        })
    };
    *render_cell.borrow_mut() = Some(render_chips.clone());

    // Gives the item the tag `item` names — a tag on offer, or the one the `Add tag "…"` result names, which
    // joins those on offer so it is given on saving, made there if need be.
    let apply_tag: Rc<dyn Fn(&str)> = {
        let (selected, names, store, filter, sync_check) =
            (selected.clone(), names.clone(), store.clone(), filter.clone(), sync_check.clone());
        let render_chips = render_chips.clone();
        Rc::new(move |item: &str| {
            let name = item.strip_prefix(ADD_PREFIX).unwrap_or(item);
            // Selected first: appending a new name binds its row at once, and the row binds from the selection.
            selected.borrow_mut().insert(name.to_owned());
            if !names.borrow().iter().any(|offered| offered == name) {
                names.borrow_mut().push(name.to_owned());
                store.append(name);
            }
            sync_check(name, true);
            filter.changed(gtk::FilterChange::Different);
            render_chips();
        })
    };

    // Keeps the `Add tag "…"` result in step with the search: there while the search names no tag on offer,
    // at the end of the results, so a partial match is still the first result.
    let update_sentinel: Rc<dyn Fn(&str)> = {
        let (store, names, sentinel) = (store.clone(), names.clone(), sentinel.clone());
        Rc::new(move |raw: &str| {
            if let Some(old) = sentinel.borrow_mut().take() {
                for position in 0..store.n_items() {
                    if store
                        .item(position)
                        .and_downcast::<gtk::StringObject>()
                        .is_some_and(|object| object.string() == old)
                    {
                        store.splice(position, 1, &[]);
                        break;
                    }
                }
            }
            let name = raw.trim();
            if !name.is_empty() && !names.borrow().iter().any(|offered| offered.to_lowercase() == name.to_lowercase()) {
                let item = format!("{ADD_PREFIX}{name}");
                store.append(&item);
                *sentinel.borrow_mut() = Some(item);
            }
        })
    };

    // One row per result: a check button and the tag's name, reflecting the selection each time it is bound;
    // or the `Add tag "…"` offer, with an add icon instead of a check.
    let factory = gtk::SignalListItemFactory::new();
    factory.connect_setup({
        let (selected, applying, render_chips) = (selected.clone(), applying.clone(), render_chips.clone());
        move |_, item| {
            let Some(item) = item.downcast_ref::<gtk::ListItem>() else { return };
            let check = gtk::CheckButton::new();
            check.set_focusable(false);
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
                if name.starts_with(ADD_PREFIX) {
                    return;
                }
                if check.is_active() {
                    selected.borrow_mut().insert(name);
                } else {
                    selected.borrow_mut().remove(&name);
                }
                render_chips();
            });
            let icon = gtk::Image::from_icon_name("list-add-symbolic");
            icon.set_visible(false);
            let label = gtk::Label::new(None);
            label.set_xalign(0.0);
            label.set_ellipsize(gtk::pango::EllipsizeMode::End);
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            row.append(&icon);
            row.append(&check);
            row.append(&label);
            item.set_child(Some(&row));
        }
    });
    factory.connect_bind({
        let (selected, applying, checks) = (selected.clone(), applying.clone(), checks.clone());
        move |_, item| {
            let (Some(name), Some(row)) = (
                item.downcast_ref::<gtk::ListItem>().and_then(|item| item.item()).and_then(|object| object.downcast::<gtk::StringObject>().ok()),
                item.downcast_ref::<gtk::ListItem>().and_then(|item| item.child()).and_then(|child| child.downcast::<gtk::Box>().ok()),
            ) else {
                return;
            };
            let (Some(icon), Some(check), Some(label)) = (
                row.first_child().and_then(|widget| widget.downcast::<gtk::Image>().ok()),
                row.first_child().and_then(|icon| icon.next_sibling()).and_then(|widget| widget.downcast::<gtk::CheckButton>().ok()),
                row.first_child()
                    .and_then(|icon| icon.next_sibling())
                    .and_then(|check| check.next_sibling())
                    .and_then(|widget| widget.downcast::<gtk::Label>().ok()),
            ) else {
                return;
            };
            applying.set(true);
            if let Some(name) = name.string().strip_prefix(ADD_PREFIX) {
                icon.set_visible(true);
                check.set_visible(false);
                label.set_label(&(add_text)(name));
            } else {
                icon.set_visible(false);
                check.set_visible(true);
                check.set_active(selected.borrow().contains(name.string().as_str()));
                label.set_label(&name.string());
            }
            applying.set(false);
            checks.borrow_mut().insert(name.string().to_string(), check);
        }
    });
    factory.connect_unbind({
        let checks = checks.clone();
        move |_, item| {
            if let Some(name) = item
                .downcast_ref::<gtk::ListItem>()
                .and_then(|item| item.item())
                .and_then(|object| object.downcast::<gtk::StringObject>().ok())
                .map(|object| object.string().to_string())
            {
                checks.borrow_mut().remove(&name);
            }
        }
    });
    list.set_factory(Some(&factory));

    let search_entry = gtk::SearchEntry::new();
    search_entry.set_placeholder_text(Some(search_placeholder));
    search_entry.set_hexpand(true);
    search_entry.connect_search_changed({
        let (query, filter, update_sentinel) = (query.clone(), filter.clone(), update_sentinel.clone());
        move |entry| {
            let text = entry.text().to_string();
            *query.borrow_mut() = text.to_lowercase();
            update_sentinel(&text);
            filter.changed(gtk::FilterChange::Different);
        }
    });
    // Activating a result row does the same for the `Add tag "…"` offer.
    list.connect_activate({
        let (filtered, apply_tag, entry) = (filtered.clone(), apply_tag.clone(), search_entry.downgrade());
        move |_, position| {
            let Some(name) = filtered
                .item(position)
                .and_downcast::<gtk::StringObject>()
                .map(|object| object.string().to_string())
            else {
                return;
            };
            if name.starts_with(ADD_PREFIX) {
                apply_tag(&name);
                if let Some(entry) = entry.upgrade() {
                    entry.set_text("");
                }
            }
        }
    });

    let current_label = gtk::Label::builder()
        .label(current_label)
        .xalign(0.0)
        .css_classes(["title-4"])
        .margin_top(12)
        .margin_bottom(6)
        .build();
    let available_label = gtk::Label::builder()
        .label(available_label)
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

    let filename = location.file_name().map_or_else(String::new, |name| name.to_string_lossy().into_owned());
    let header = adw::HeaderBar::new();
    header.set_title_widget(Some(&adw::WindowTitle::new(title, &filename)));
    let cancel = gtk::Button::with_label("Cancel");
    header.pack_start(&cancel);
    header.pack_end(&save);
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&header);
    toolbar.set_content(Some(&body));
    let dialog = adw::Dialog::builder().content_width(520).content_height(560).child(&toolbar).build();

    render_chips();

    cancel.connect_clicked({
        let dialog = dialog.clone();
        move |_| {
            dialog.close();
        }
    });
    // Saving: what is checked now, or just closing when nothing changed, as Enter in an empty search does.
    let do_save: Rc<dyn Fn()> = {
        let (dialog, parent, selected, save, cancel, save_fn, initial) =
            (dialog.clone(), parent.downgrade(), selected.clone(), save.clone(), cancel.clone(), save_fn.clone(), initial.clone());
        Rc::new(move || {
            if *selected.borrow() == initial {
                dialog.close();
                return;
            }
            let chosen: Vec<String> = selected.borrow().iter().cloned().collect();
            save.set_sensitive(false);
            cancel.set_sensitive(false);
            let (dialog, parent, save, cancel) = (dialog.clone(), parent.clone(), save.clone(), cancel.clone());
            let done: Rc<dyn Fn(Result<(), String>)> = Rc::new(move |result| {
                match result {
                    Ok(()) => {
                        if let Some(window) = parent.upgrade() {
                            window.notify(saved_message);
                        }
                        dialog.close();
                    }
                    Err(err) => {
                        if let Some(window) = parent.upgrade() {
                            window.notify_error(&format!("{error_prefix}: {err}"));
                        }
                        save.set_sensitive(true);
                        cancel.set_sensitive(true);
                    }
                }
            });
            save_fn(chosen, done);
        })
    };
    save.connect_clicked({
        let do_save = do_save.clone();
        move |_| do_save()
    });
    // Enter gives the highlighted result to the item and clears the search; with nothing typed, it saves and closes.
    search_entry.connect_activate({
        let (selection, apply_tag, entry, do_save) = (selection.clone(), apply_tag.clone(), search_entry.downgrade(), do_save.clone());
        move |_| {
            let Some(entry) = entry.upgrade() else { return };
            if entry.text().trim().is_empty() {
                do_save();
                return;
            }
            let Some(name) = selection
                .selected_item()
                .and_then(|object| object.downcast::<gtk::StringObject>().ok())
                .map(|object| object.string().to_string())
            else {
                return;
            };
            apply_tag(&name);
            entry.set_text("");
        }
    });
    // Up and down move the highlight through the results, and Escape closes without saving: the list itself
    // and its rows' widgets are not tabbed through.
    let move_selection: Rc<dyn Fn(i32)> = {
        let (selection, filtered, list) = (selection.clone(), filtered.clone(), list.clone());
        Rc::new(move |step: i32| {
            let count = filtered.n_items();
            if count == 0 {
                return;
            }
            let current = selection.selected();
            let next = if current == gtk::INVALID_LIST_POSITION {
                if step < 0 { count - 1 } else { 0 }
            } else {
                (current as i32 + step).clamp(0, count as i32 - 1) as u32
            };
            selection.set_selected(next);
            list.scroll_to(next, gtk::ListScrollFlags::SELECT, None);
        })
    };
    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    keys.connect_key_pressed({
        let (dialog, move_selection) = (dialog.clone(), move_selection.clone());
        move |_, keyval, _, _| match keyval {
            gtk::gdk::Key::Escape => {
                dialog.close();
                gtk::glib::Propagation::Stop
            }
            gtk::gdk::Key::Down => {
                move_selection(1);
                gtk::glib::Propagation::Stop
            }
            gtk::gdk::Key::Up => {
                move_selection(-1);
                gtk::glib::Propagation::Stop
            }
            _ => gtk::glib::Propagation::Proceed,
        }
    });
    search_entry.add_controller(keys);
    dialog.present(Some(parent));
    // The search is where the typing happens, so it has the focus from the start.
    let search_entry = search_entry.clone();
    glib::idle_add_local_once(move || {
        search_entry.grab_focus();
    });
}

/// A pill for one of the item's tags or performers: its name, and an × button that takes it off. The × is
/// not tabbed to, as the list is moved through with the up and down keys and chips come off by their ×.
fn chip(tag: &str, removed: impl Fn(&str) + 'static) -> gtk::Box {
    let label = gtk::Label::new(Some(tag));
    let close_icon = gtk::Image::from_icon_name("window-close-symbolic");
    close_icon.set_pixel_size(12);
    let close = gtk::Button::new();
    close.set_child(Some(&close_icon));
    close.set_focusable(false);
    close.set_tooltip_text(Some("Remove"));
    close.add_css_class("flat");
    close.add_css_class("circular");
    let pill = gtk::Box::new(gtk::Orientation::Horizontal, 2);
    pill.add_css_class("tag-chip");
    pill.append(&label);
    pill.append(&close);
    let tag = tag.to_owned();
    let removed = Rc::new(removed);
    // A flow box's child takes the click meant for the × button inside it, so it never fires: the pill itself
    // takes the press, in the capture phase, before the button or the flow box can.
    let gesture = gtk::GestureClick::new();
    gesture.set_propagation_phase(gtk::PropagationPhase::Capture);
    {
        let removed = removed.clone();
        let tag = tag.clone();
        gesture.connect_pressed(move |gesture, _, _, _| {
            gesture.set_state(gtk::EventSequenceState::Claimed);
            removed(&tag);
        });
    }
    pill.add_controller(gesture);
    {
        let removed = removed.clone();
        let tag = tag.clone();
        close.connect_clicked(move |_| removed(&tag));
    }
    pill
}
