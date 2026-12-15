//! The property editor: a modal over a window showing, as labelled fields, the properties of the item in
//! front of the user that its filesystem lets it change — such as a Stash scene's or image's title, code,
//! details, date and URLs, where it is one — with Save and Cancel. Only what was changed is given to the
//! filesystem on saving, so a property left as it was is not sent again.

use std::cell::Cell;
use std::rc::Rc;

use gtk::glib;
use gtk::prelude::*;

use adw::prelude::AdwDialogExt;

use crate::vfs::{self, EditableProperty, Location, PropertyKind};

use super::window::Window;

/// The fields' widgets, kept so their values now can be read back whole on saving.
enum FieldWidget {
    Entry(gtk::Entry),
    Text(gtk::TextView),
    Switch(gtk::Switch),
}

impl FieldWidget {
    /// The field's value now, as text: for a switch, `true` or `false`.
    fn value(&self) -> String {
        match self {
            FieldWidget::Entry(entry) => entry.text().to_string(),
            FieldWidget::Text(view) => {
                let buffer = view.buffer();
                let (start, end) = buffer.bounds();
                buffer.text(&start, &end, false).to_string()
            }
            FieldWidget::Switch(switch) => if switch.is_active() { "true" } else { "false" }.to_owned(),
        }
    }
}

/// The editable properties of the item at `location`, ready to be edited over `parent`. Asking the
/// filesystem for them happens in the background, as a server may be slow to answer.
pub fn present(parent: &Window, location: Location) {
    let weak = parent.downgrade();
    glib::spawn_future_local(async move {
        let properties = vfs::editable_properties(&location).await;
        let Some(window) = weak.upgrade() else { return };
        match properties {
            Ok(properties) if !properties.is_empty() => show(&window, location, properties),
            Ok(_) => window.notify_error("This item has no properties that can be changed"),
            Err(err) => window.notify_error(&format!("Could not read the properties of this item: {err}")),
        }
    });
}

/// The editor itself, over `parent`: one labelled field per property, with Save enabled only while what
/// they show differs from what they opened with.
fn show(parent: &Window, location: Location, properties: Vec<EditableProperty>) {
    let save = gtk::Button::with_label("Save");
    save.add_css_class("suggested-action");
    save.set_sensitive(false);
    let cancel = gtk::Button::with_label("Cancel");

    let changed_cell: Rc<Cell<bool>> = Rc::new(Cell::new(false));
    let widgets: Rc<std::cell::RefCell<Vec<(String, String, FieldWidget)>>> = Rc::new(std::cell::RefCell::new(Vec::new()));
    let refresh_sensitive = {
        let (widgets, changed_cell, save) = (widgets.clone(), changed_cell.clone(), save.clone());
        Rc::new(move || {
            let changed = widgets.borrow().iter().any(|(_, initial, widget)| &widget.value() != initial);
            changed_cell.set(changed);
            save.set_sensitive(changed);
        })
    };

    let fields = gtk::Box::new(gtk::Orientation::Vertical, 12);
    for property in &properties {
        let label = gtk::Label::builder().label(&property.label).xalign(0.0).css_classes(["title-4"]).build();
        fields.append(&label);
        let refresh = refresh_sensitive.clone();
        let widget = match property.kind {
            PropertyKind::Bool => {
                let switch = gtk::Switch::new();
                switch.set_active(matches!(property.value.as_str(), "true" | "True" | "1"));
                switch.set_halign(gtk::Align::Start);
                switch.connect_active_notify(move |_| refresh());
                FieldWidget::Switch(switch)
            }
            PropertyKind::Multiline => {
                let view = gtk::TextView::new();
                view.buffer().set_text(&property.value);
                view.set_wrap_mode(gtk::WrapMode::WordChar);
                view.set_height_request(72);
                view.buffer().connect_changed(move |_| refresh());
                FieldWidget::Text(view)
            }
            PropertyKind::Text => {
                let entry = gtk::Entry::new();
                entry.set_text(&property.value);
                entry.set_hexpand(true);
                entry.connect_changed(move |_| refresh());
                FieldWidget::Entry(entry)
            }
        };
        match &widget {
            FieldWidget::Entry(entry) => fields.append(entry),
            FieldWidget::Text(view) => fields.append(view),
            FieldWidget::Switch(switch) => fields.append(switch),
        }
        widgets.borrow_mut().push((property.key.clone(), property.value.clone(), widget));
    }

    let scrolled = gtk::ScrolledWindow::builder().child(&fields).vexpand(true).min_content_height(160).build();
    let body = gtk::Box::new(gtk::Orientation::Vertical, 0);
    body.set_margin_start(12);
    body.set_margin_end(12);
    body.set_margin_top(12);
    body.set_margin_bottom(12);
    body.append(&scrolled);

    let filename = location.file_name().map_or_else(String::new, |name| name.to_string_lossy().into_owned());
    let header = adw::HeaderBar::new();
    header.set_title_widget(Some(&adw::WindowTitle::new("Edit Properties", &filename)));
    header.pack_start(&cancel);
    header.pack_end(&save);
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&header);
    toolbar.set_content(Some(&body));
    let dialog = adw::Dialog::builder().content_width(480).content_height(560).child(&toolbar).build();

    cancel.connect_clicked({
        let dialog = dialog.clone();
        move |_| {
            dialog.close();
        }
    });
    save.connect_clicked({
        let (dialog, parent, widgets, save, cancel) =
            (dialog.clone(), parent.downgrade(), widgets.clone(), save.clone(), cancel.clone());
        let location = location.clone();
        move |_| {
            let changed: Vec<(String, String)> = widgets
                .borrow()
                .iter()
                .filter(|(_, initial, widget)| &widget.value() != initial)
                .map(|(key, _, widget)| (key.clone(), widget.value()))
                .collect();
            if changed.is_empty() {
                dialog.close();
                return;
            }
            save.set_sensitive(false);
            cancel.set_sensitive(false);
            let (dialog, parent, save, cancel) = (dialog.clone(), parent.clone(), save.clone(), cancel.clone());
            let location = location.clone();
            glib::spawn_future_local(async move {
                match vfs::set_properties(&location, &changed).await {
                    Ok(()) => {
                        if let Some(window) = parent.upgrade() {
                            window.properties_changed(&location, &changed);
                            window.notify("Properties updated");
                        }
                        dialog.close();
                    }
                    Err(err) => {
                        if let Some(window) = parent.upgrade() {
                            window.notify_error(&format!("Could not update the properties: {err}"));
                        }
                        save.set_sensitive(true);
                        cancel.set_sensitive(true);
                    }
                }
            });
        }
    });

    // Escape closes without saving.
    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    keys.connect_key_pressed({
        let dialog = dialog.clone();
        move |_, keyval, _, _| {
            if keyval == gtk::gdk::Key::Escape {
                dialog.close();
                gtk::glib::Propagation::Stop
            } else {
                gtk::glib::Propagation::Proceed
            }
        }
    });
    body.add_controller(keys);

    dialog.present(Some(parent));
    // The first field is where the typing happens, as the title usually is.
    let first = widgets.borrow().first().map(|(_, _, widget)| match widget {
        FieldWidget::Entry(entry) => entry.clone().upcast::<gtk::Widget>(),
        FieldWidget::Text(view) => view.clone().upcast::<gtk::Widget>(),
        FieldWidget::Switch(switch) => switch.clone().upcast::<gtk::Widget>(),
    });
    if let Some(first) = first {
        glib::idle_add_local_once(move || {
            first.grab_focus();
        });
    }
}
