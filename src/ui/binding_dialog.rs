//! The dialog that adds or changes a binding of an action: a chord captured from the keyboard, the context the
//! binding is active in, for an action that takes a value, the value the binding passes, for the action that runs a
//! script, the script, and for the action that shows a notification, its message, level and duration. It warns when
//! the chord is already bound to an action whose context overlaps, and says which binding wins. A binding that
//! shares its chord and context with another action's replaces it.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use gtk::glib;

use crate::keybindings::actions::{
    target_info, value_info, ActionInfo, Scope, TargetInfo, DEFAULT_NOTIFICATION_SECONDS, MAX_NOTIFICATION_SECONDS,
    NOTIFICATION_LEVELS,
};
use crate::services::scripts::read_scripts;
use crate::keybindings::{self, chord::Chord, Binding, Notification};
use super::key_handler::chord_from_event;
use super::keybind_label::KeybindLabel;

/// Opens the dialog over `parent` for `action`. `existing` is the binding being changed, or `None` to add one.
/// `on_save` receives the binding as the dialog leaves it, with the chord as typed. With `on_delete`, the dialog also
/// offers to delete the binding.
pub fn show(
    parent: &impl IsA<gtk::Widget>,
    action: &'static ActionInfo,
    existing: Option<Binding>,
    on_save: impl Fn(Binding) + 'static,
    on_delete: Option<Box<dyn Fn()>>,
) {
    let existing_value = existing.as_ref().and_then(|binding| binding.value);
    let existing_context = existing.as_ref().map(|binding| binding.context);
    let existing_target = existing.as_ref().and_then(|binding| binding.target.clone());
    let existing_script = existing.as_ref().and_then(|binding| binding.script.clone());
    let existing_notification = existing.as_ref().and_then(|binding| binding.notification.clone());
    let existing = existing.map(|binding| binding.chord);
    let heading = if existing.is_some() { "Change Binding" } else { "Add Binding" };
    let dialog = adw::AlertDialog::new(Some(heading), Some(action.label));
    if on_delete.is_some() {
        dialog.add_response("delete", "Delete");
        dialog.set_response_appearance("delete", adw::ResponseAppearance::Destructive);
    }
    dialog.add_response("cancel", "Cancel");
    dialog.add_response("save", "Save");
    dialog.set_response_appearance("save", adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some("save"));
    dialog.set_close_response("cancel");

    let chord: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(existing.clone()));
    // A new binding starts by waiting for its key; an existing one waits for a click on its chord.
    let capturing = Rc::new(Cell::new(existing.is_none()));
    let capture = gtk::Button::new();
    let conflict = gtk::Label::new(None);
    conflict.set_wrap(true);
    conflict.set_xalign(0.0);
    conflict.add_css_class("warning");
    conflict.set_visible(false);

    // The context the binding is active in, one of the action's contexts, starting at the binding's own or the
    // action's default. A change to it can clash the chord with another action, so it refreshes the warning.
    let titles: Vec<&str> = action.contexts().iter().map(|context| context.title()).collect();
    let contexts = gtk::DropDown::from_strings(&titles);
    let start = existing_context.unwrap_or(action.default_context());
    contexts.set_selected(action.contexts().iter().position(|context| *context == start).unwrap_or(0) as u32);
    contexts.set_hexpand(true);

    // The scripts to pick from, for the action that runs one: those on the Scripts page, and the one the binding
    // already runs if it has since been removed from there, so changing the binding does not silently swap it.
    let scripts = action.takes_script().then(|| {
        let settings = crate::settings::app_settings();
        let mut names: Vec<String> = read_scripts(&settings).into_iter().map(|script| script.name).collect();
        if let Some(script) = existing_script.as_ref().filter(|script| !names.contains(script)) {
            names.push(script.clone());
        }
        names
    });
    let script_picker = scripts.as_ref().map(|names| {
        let shown: Vec<&str> = names.iter().map(String::as_str).collect();
        let picker = gtk::DropDown::from_strings(&shown);
        picker.set_hexpand(true);
        if let Some(index) = existing_script.as_ref().and_then(|script| names.iter().position(|name| name == script)) {
            picker.set_selected(index as u32);
        }
        picker
    });
    // A binding of the script action cannot be saved without a script to run.
    let can_save = scripts.as_ref().is_none_or(|names| !names.is_empty());

    // The notification, for the action that shows one: its message, level and how long it stays.
    let notification_fields = action.takes_notification().then(|| {
        let message = gtk::Entry::new();
        message.set_placeholder_text(Some("Message"));
        message.set_hexpand(true);
        let level = gtk::DropDown::from_strings(&["Info", "Success", "Warning", "Error", "Plain"]);
        level.set_hexpand(true);
        let seconds = gtk::SpinButton::with_range(0.5, MAX_NOTIFICATION_SECONDS, 0.5);
        seconds.set_digits(1);
        seconds.set_hexpand(true);
        match &existing_notification {
            Some(notification) => {
                message.set_text(&notification.message);
                level.set_selected(NOTIFICATION_LEVELS.iter().position(|name| *name == notification.level).unwrap_or(0) as u32);
                seconds.set_value(notification.seconds);
            }
            None => seconds.set_value(DEFAULT_NOTIFICATION_SECONDS),
        }
        (message, level, seconds)
    });

    let refresh = {
        let dialog = dialog.clone();
        let chord = chord.clone();
        let capture = capture.clone();
        let conflict = conflict.clone();
        let contexts = contexts.clone();
        let existing = existing.clone();
        let message_field = notification_fields.as_ref().map(|(message, ..)| message.clone());
        Rc::new(move || {
            let Some(text) = chord.borrow().clone() else {
                capture.set_child(Some(&gtk::Label::new(Some("Press a key\u{2026}"))));
                dialog.set_response_enabled("save", false);
                conflict.set_visible(false);
                return;
            };
            capture.set_child(Some(&KeybindLabel::new(&text)));
            // A notification cannot be saved without a message to show.
            let has_message = message_field.as_ref().is_none_or(|message| !message.text().trim().is_empty());
            dialog.set_response_enabled("save", can_save && has_message);
            let clashes = keybindings::with_table(|table| table.conflicts(action.name, &text, selected_context(action, &contexts)));
            conflict.set_visible(!clashes.is_empty());
            let context = selected_context(action, &contexts);
            // The action may not have the same key twice in a context; that is the one clash that cannot be saved.
            let canonical = crate::keybindings::chord::canonical(&text).unwrap_or_else(|| text.clone());
            let kept = existing.as_deref().zip(existing_context).is_some_and(|(chord, was)| crate::keybindings::chord::canonical(chord).as_deref() == Some(canonical.as_str()) && was == context);
            let twice = !kept && keybindings::with_table(|table| table.bindings(action.name).iter().any(|bound| bound.chord == canonical && bound.context == context));
            if twice {
                dialog.set_response_enabled("save", false);
                conflict.set_visible(true);
                conflict.set_use_markup(true);
                conflict.set_label(&format!("<b>{}</b> already has this key in the <b>{}</b> context.", glib::markup_escape_text(action.label), context.title()));
                return;
            }
            let lines: Vec<String> = clashes
                .iter()
                .map(|(clash, clash_context)| {
                    let last_key = keybindings::with_table(|table| table.binding_count(clash.name)) == 1;
                    keybindings::BindingTable::describe_conflict(context, clash, *clash_context, last_key)
                })
                .collect();
            conflict.set_use_markup(true);
            conflict.set_label(&lines.join("\n"));
        })
    };
    refresh();
    {
        let refresh = refresh.clone();
        contexts.connect_selected_notify(move |_| refresh());
    }
    if let Some((message, ..)) = &notification_fields {
        let refresh = refresh.clone();
        message.connect_changed(move |_| refresh());
    }

    {
        let capturing = capturing.clone();
        capture.connect_clicked(move |_| capturing.set(true));
    }

    let content = gtk::Box::new(gtk::Orientation::Vertical, 12);
    content.append(&capture);
    let context_row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    context_row.append(&gtk::Label::new(Some("Active in")));
    context_row.append(&contexts);
    content.append(&context_row);
    // The target, for an action that chooses one, starting at the binding's own or the action's default. The
    // Settings action chooses its page and tab in two dropdowns, the tab one following the page; the Open
    // Settings to Option action chooses its preference in a searched list, there being one per preference.
    let settings_places = (action.name == "win.settings").then(|| {
        let info = target_info(action.name).expect("the Settings action chooses a place");
        let current = info.name(existing_target.as_deref());
        let mut current_parts = current.splitn(2, '/');
        let current_page = current_parts.next().unwrap_or(info.default);
        let current_tab = current_parts.next();
        let pages = settings_pages(&info);
        let page_picker =
            gtk::DropDown::from_strings(&pages.iter().map(|(_, title)| *title).collect::<Vec<_>>());
        page_picker.set_selected(pages.iter().position(|(value, _)| *value == current_page).unwrap_or(0) as u32);
        page_picker.set_hexpand(true);
        let tab_picker = gtk::DropDown::from_strings(&[]);
        tab_picker.set_hexpand(true);
        let tab_values: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
        let tab_row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        tab_row.append(&gtk::Label::new(Some("Tab")));
        tab_row.append(&tab_picker);
        tab_row.set_visible(fill_settings_tabs(&info, current_page, &tab_picker, &tab_values));
        if let Some(tab) = current_tab {
            let wanted = format!("{current_page}/{tab}");
            if let Some(position) = tab_values.borrow().iter().position(|value| value == &wanted) {
                tab_picker.set_selected(position as u32);
            }
        }
        page_picker.connect_selected_notify({
            let tab_picker = tab_picker.clone();
            let tab_values = tab_values.clone();
            let tab_row = tab_row.clone();
            move |picker| {
                let page = pages.get(picker.selected() as usize).map_or(info.default, |(value, _)| *value);
                tab_row.set_visible(fill_settings_tabs(&info, page, &tab_picker, &tab_values));
                if !tab_values.borrow().is_empty() {
                    tab_picker.set_selected(0);
                }
            }
        });
        let page_row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        page_row.append(&gtk::Label::new(Some("Page")));
        page_row.append(&page_picker);
        content.append(&page_row);
        content.append(&tab_row);
        (tab_picker, tab_values)
    });
    let settings_option = (action.name == "win.settings-option").then(|| {
        let info = target_info(action.name).expect("the Open Settings to Option action chooses a preference");
        let selected: Rc<RefCell<String>> = Rc::new(RefCell::new(info.name(existing_target.as_deref()).to_string()));
        let shown: Rc<RefCell<Vec<usize>>> = Rc::new(RefCell::new(Vec::new()));
        let search = gtk::SearchEntry::new();
        search.set_placeholder_text(Some("Search preferences"));
        search.set_hexpand(true);
        let list = gtk::ListBox::builder().selection_mode(gtk::SelectionMode::Single).build();
        list.add_css_class("boxed-list");
        let scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .max_content_height(240)
            .propagate_natural_height(true)
            .hexpand(true)
            .child(&list)
            .build();
        let refill = {
            let list = list.clone();
            let shown = shown.clone();
            let selected = selected.clone();
            Rc::new(move |query: &str| {
                let needle = query.to_lowercase();
                let matches: Vec<usize> = info
                    .choices
                    .iter()
                    .enumerate()
                    .filter(|(_, (_, title))| needle.is_empty() || title.to_lowercase().contains(&needle))
                    .map(|(index, _)| index)
                    .take(25)
                    .collect();
                *shown.borrow_mut() = matches.clone();
                while let Some(child) = list.first_child() {
                    list.remove(&child);
                }
                for &index in &matches {
                    let row = gtk::ListBoxRow::new();
                    let label = gtk::Label::new(Some(info.choices[index].1));
                    label.set_xalign(0.0);
                    row.set_child(Some(&label));
                    list.append(&row);
                    if info.choices[index].0 == selected.borrow().as_str() {
                        list.select_row(Some(&row));
                    }
                }
            })
        };
        refill("");
        search.connect_search_changed({
            let refill = refill.clone();
            move |entry| refill(&entry.text())
        });
        list.connect_row_selected({
            let shown = shown.clone();
            let selected = selected.clone();
            move |_, row| {
                if let Some(index) = row.and_then(|row| shown.borrow().get(row.index() as usize).copied()) {
                    *selected.borrow_mut() = info.choices[index].0.to_string();
                }
            }
        });
        content.append(&search);
        content.append(&scroll);
        selected
    });
    let target = if settings_places.is_none() && settings_option.is_none() {
        target_info(action.name).map(|info| {
            let titles: Vec<&str> = info.choices.iter().map(|(_, title)| *title).collect();
            let picker = gtk::DropDown::from_strings(&titles);
            let current = info.name(existing_target.as_deref());
            picker.set_selected(info.choices.iter().position(|(name, _)| *name == current).unwrap_or(0) as u32);
            picker.set_hexpand(true);
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
            row.append(&gtk::Label::new(Some(info.label)));
            row.append(&picker);
            content.append(&row);
            (info, picker)
        })
    } else {
        None
    };
    if let (Some(picker), Some(names)) = (&script_picker, &scripts) {
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        row.append(&gtk::Label::new(Some("Script")));
        if names.is_empty() {
            let hint = gtk::Label::new(Some("There are no scripts yet. Add one on the Scripts page."));
            hint.set_wrap(true);
            hint.set_xalign(0.0);
            hint.add_css_class("dim-label");
            row.append(&hint);
        } else {
            row.append(picker);
        }
        content.append(&row);
    }
    if let Some((message, level, seconds)) = &notification_fields {
        for (title, field) in [("Message", message.upcast_ref::<gtk::Widget>()), ("Level", level.upcast_ref()), ("Seconds", seconds.upcast_ref())] {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
            row.append(&gtk::Label::new(Some(title)));
            row.append(field);
            content.append(&row);
        }
    }
    // The value, for an action that takes one, starting at the binding's own or the action's default.
    let value = value_info(action.name).map(|info| {
        let spin = gtk::SpinButton::with_range(info.min, info.max, info.step);
        spin.set_digits(info.digits);
        spin.set_value(existing_value.unwrap_or(info.default));
        spin.set_hexpand(true);
        let label = gtk::Label::new(Some(info.label));
        // The value as it will be shown, in its unit, beside the field.
        let shown = gtk::Label::new(Some(&info.format(spin.value())));
        shown.add_css_class("dim-label");
        shown.set_width_chars(12);
        shown.set_xalign(0.0);
        spin.connect_value_changed({
            let shown = shown.clone();
            move |spin| shown.set_label(&info.format(spin.value()))
        });
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        row.append(&label);
        row.append(&spin);
        row.append(&shown);
        content.append(&row);
        spin
    });
    content.append(&conflict);
    dialog.set_extra_child(Some(&content));

    // While capturing, the next key press is the chord. Other presses go to the dialog as usual.
    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    {
        let chord = chord.clone();
        let capturing = capturing.clone();
        let refresh = refresh.clone();
        keys.connect_key_pressed(move |_, key, _, state| {
            crate::debug_log!("keybinding: capture key={key:?} name={:?} modifiers={state:?} capturing={}", key.name(), capturing.get());
            if !capturing.get() {
                return glib::Propagation::Proceed;
            }
            let Some(captured) = chord_from_event(key, state) else { return glib::Propagation::Stop };
            capturing.set(false);
            chord.replace(Some(Chord::format(&captured)));
            refresh();
            glib::Propagation::Stop
        });
    }
    dialog.add_controller(keys);

    dialog.connect_response(None, move |_, response| {
        if response == "delete" {
            if let Some(on_delete) = &on_delete {
                on_delete();
            }
            return;
        }
        if response != "save" {
            return;
        }
        let Some(text) = chord.borrow().clone() else { return };
        let script = script_picker.as_ref().zip(scripts.as_ref()).and_then(|(picker, names)| names.get(picker.selected() as usize).cloned());
        let notification = notification_fields.as_ref().map(|(message, level, seconds)| Notification {
            message: message.text().trim().to_owned(),
            level: NOTIFICATION_LEVELS.get(level.selected() as usize).copied().unwrap_or("info").to_owned(),
            seconds: seconds.value(),
        });
        let chosen = if let Some((tab_picker, tab_values)) = &settings_places {
            tab_values.borrow().get(tab_picker.selected() as usize).cloned()
        } else if let Some(selected) = &settings_option {
            Some(selected.borrow().clone())
        } else {
            target.as_ref().and_then(|(info, picker)| {
                let (name, _) = info.choices.get(picker.selected() as usize)?;
                Some((*name).to_owned())
            })
        };
        let target = chosen.filter(|name| target_info(action.name).is_none_or(|info| name != info.default));
        on_save(Binding {
            chord: text,
            context: selected_context(action, &contexts),
            value: value.as_ref().map(gtk::SpinButton::value),
            target,
            script,
            notification,
        });
    });
    adw::prelude::AdwDialogExt::present(&dialog, Some(parent.as_ref()));
}

/// The context the dropdown shows, one of the action's contexts.
fn selected_context(action: &ActionInfo, contexts: &gtk::DropDown) -> Scope {
    action.contexts().get(contexts.selected() as usize).copied().unwrap_or(action.default_context())
}

/// The pages a Settings action target names, in the order its choices list them.
fn settings_pages(info: &TargetInfo) -> Vec<(&'static str, &'static str)> {
    info.choices.iter().filter(|(value, _)| !value.contains('/')).copied().collect()
}

/// The tabs of `page` a Settings action target names, as their values and their own titles, in the order its
/// choices list them.
fn settings_tabs(info: &TargetInfo, page: &str) -> Vec<(String, String)> {
    info.choices
        .iter()
        .filter(|(value, _)| value.split('/').count() == 2 && value.split('/').next() == Some(page))
        .map(|(value, title)| (value.to_string(), title.rsplit(" › ").next().unwrap_or(title).to_string()))
        .collect()
}

/// Fills the tab dropdown for `page` with its tabs, keeping their values in `tab_values` in the same order.
/// Returns whether the tab dropdown should be shown at all: it is hidden where a page has no choice of tabs --
/// the Default page, which has none, and pages with a single tab.
fn fill_settings_tabs(
    info: &TargetInfo,
    page: &str,
    tab_picker: &gtk::DropDown,
    tab_values: &RefCell<Vec<String>>,
) -> bool {
    let tabs = settings_tabs(info, page);
    let shown = tabs.len() > 1;
    let titles: Vec<&str> = tabs.iter().map(|(_, title)| title.as_str()).collect();
    tab_picker.set_model(Some(&gtk::StringList::new(&titles)));
    *tab_values.borrow_mut() = tabs.into_iter().map(|(value, _)| value).collect();
    shown
}
